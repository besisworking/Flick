//! Состояние проверки типов и общие части: сведения об объявлениях, сообщения,
//! названия типов для людей и классификация типов по допустимым операциям.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use diagnostics::{Code, Diagnostic, codes};
use name_resolution::{ModuleId, ProgramFile, Resolution, ResolvedProgram, SymbolId, SymbolKind};
use source_files::{FileId, Span};
use syntax_tree::{Item, PassingMode};

use crate::registers::RegisterInfo;
use crate::types::{Contract, Primitive, Type, TypeParameter};
use crate::{Location, TypedProgram};

/// Поле структуры или значение варианта: `int32 deltaX` или безымянное `KeyCode`.
#[derive(Debug, Clone)]
pub struct FieldInfo {
    pub name: Option<String>,
    pub field_type: Type,
    /// Способ передачи — только у параметров функций (`exclusive Projectile projectile`).
    pub passing: Option<PassingMode>,
}

impl FieldInfo {
    pub fn new(name: Option<String>, field_type: Type) -> Self {
        FieldInfo {
            name,
            field_type,
            passing: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VariantInfo {
    pub symbol: SymbolId,
    pub name: String,
    pub payload: Vec<FieldInfo>,
}

/// Сигнатура функции, задачи, метода или конструктора варианта.
#[derive(Debug, Clone)]
pub struct Signature {
    /// Параметры типа, которые выводятся при вызове. У метода обобщённого типа это
    /// и параметры типа (`T` в `extend Box<T>`), и собственные параметры метода.
    pub inferred_parameters: Vec<TypeParameter>,
    /// Параметры, которые можно указать явно: `Choose<uint8>(...)`.
    pub explicit_parameters: Vec<TypeParameter>,
    /// `this` метода: способ передачи и тип. У функций и статических методов — `None`.
    pub receiver: Option<(Option<PassingMode>, Type)>,
    pub parameters: Vec<FieldInfo>,
    pub return_type: Type,
}

/// Можно ли менять значение, названное локальным именем.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Changeable,
    ReadOnly(ReadOnlyReason),
}

/// Почему значение нельзя менять — для понятного сообщения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadOnlyReason {
    SharedParameter,
    SharedReceiver,
    LetVariable,
    TypedVariable,
    LoopVariable,
    PatternVariable,
    Region,
}

impl ReadOnlyReason {
    pub(crate) fn description(self) -> &'static str {
        match self {
            ReadOnlyReason::SharedParameter => "a `shared` parameter",
            ReadOnlyReason::SharedReceiver => "`shared` in this method",
            ReadOnlyReason::LetVariable => "declared with `let`",
            ReadOnlyReason::TypedVariable => "declared without `mutable`",
            ReadOnlyReason::LoopVariable => "a loop variable",
            ReadOnlyReason::PatternVariable => "a pattern variable",
            ReadOnlyReason::Region => "a region",
        }
    }

    pub(crate) fn help(self) -> &'static str {
        match self {
            ReadOnlyReason::SharedParameter => "declare the parameter as `exclusive` to change it",
            ReadOnlyReason::SharedReceiver => {
                "declare the method with `exclusive this` to change it"
            }
            ReadOnlyReason::LetVariable => "declare it with `var` to change it",
            ReadOnlyReason::TypedVariable => "declare it as `mutable Type` to change it",
            ReadOnlyReason::LoopVariable => {
                "write `for (var ...)` for a changeable copy or `for (exclusive ...)` to change the elements"
            }
            ReadOnlyReason::PatternVariable => "copy it into a `var` to change it",
            ReadOnlyReason::Region => "a region is changed only by allocating in it",
        }
    }
}

/// Состояние вычисления цели псевдонима: нужно, чтобы найти псевдонимы, ссылающиеся на себя.
#[derive(Debug, Clone)]
pub(crate) enum AliasState {
    InProgress,
    Done(Type),
}

/// Библиотечные типы, встроенные в компилятор.
#[derive(Debug, Default)]
pub(crate) struct LibraryTypes {
    pub(crate) array: Option<SymbolId>,
    /// `Columns<T>`: массив структур, хранимый по столбцам (`types-v1.md`, раздел 17).
    pub(crate) columns: Option<SymbolId>,
    pub(crate) result: Option<SymbolId>,
    pub(crate) text: Option<SymbolId>,
    pub(crate) option: Option<SymbolId>,
    pub(crate) region: Option<SymbolId>,
    pub(crate) memory_error: Option<SymbolId>,
    pub(crate) device_registers: Option<SymbolId>,
    pub(crate) processor: Option<SymbolId>,
    pub(crate) wait_error: Option<SymbolId>,
    pub(crate) console: Option<SymbolId>,
    pub(crate) test: Option<SymbolId>,
    /// Отладочные отметки `Trace.Hit()` / `Trace.Value(label, value)` (`flick trace`).
    pub(crate) trace: Option<SymbolId>,
    pub(crate) atomic: Option<SymbolId>,
    pub(crate) hash: Option<SymbolId>,
    pub(crate) text_characters: Option<SymbolId>,
    pub(crate) text_error: Option<SymbolId>,
    pub(crate) benchmark: Option<SymbolId>,
    pub(crate) dma_region: Option<SymbolId>,
    pub(crate) port: Option<SymbolId>,
    pub(crate) interrupt_frame: Option<SymbolId>,
    pub(crate) file: Option<SymbolId>,
    pub(crate) file_error: Option<SymbolId>,
    pub(crate) clock: Option<SymbolId>,
    pub(crate) gpu: Option<SymbolId>,
    pub(crate) gpu_array: Option<SymbolId>,
    pub(crate) gpu_atomic_array: Option<SymbolId>,
    pub(crate) gpu_texture: Option<SymbolId>,
    pub(crate) gpu_float_texture: Option<SymbolId>,
    pub(crate) gpu_depth_buffer: Option<SymbolId>,
    pub(crate) group_values: Option<SymbolId>,
    pub(crate) gpu_thread: Option<SymbolId>,
    pub(crate) gpu_error: Option<SymbolId>,
    pub(crate) screen: Option<SymbolId>,
    pub(crate) screen_error: Option<SymbolId>,
    pub(crate) key: Option<SymbolId>,
    pub(crate) audio_output: Option<SymbolId>,
    pub(crate) network: Option<SymbolId>,
    pub(crate) audio_error: Option<SymbolId>,
    pub(crate) gamepad: Option<SymbolId>,
    pub(crate) gamepad_button: Option<SymbolId>,
}

pub(crate) struct Checker<'a> {
    pub(crate) files: &'a [ProgramFile<'a>],
    pub(crate) program: &'a ResolvedProgram,
    /// Объявление верхнего уровня по его символу и файл, в котором оно лежит.
    pub(crate) items: HashMap<SymbolId, (FileId, &'a Item)>,
    pub(crate) struct_fields: HashMap<SymbolId, Vec<FieldInfo>>,
    /// Значения полей по умолчанию (`float32 mass = 1.0`): (структура, поле) → файл и
    /// выражение-константа. Такое поле можно не писать в литерале значения.
    pub(crate) field_defaults: HashMap<(SymbolId, String), (FileId, syntax_tree::Expression)>,
    /// Закрытые поля структур (без `public`): видны только модулю структуры.
    pub(crate) private_fields: HashSet<(SymbolId, String)>,
    /// Курсоры циклов `for`: место перебираемого выражения → метод `Next`.
    pub(crate) cursor_methods: BTreeMap<Location, SymbolId>,
    /// Эффекты каждой функции и метода: нужны, когда функция становится значением.
    pub(crate) function_effects: HashMap<SymbolId, crate::types::FunctionEffects>,
    /// Типы-ресурсы (`resource struct`, `resource enum`): у значения один владелец.
    pub(crate) resource_types: HashSet<SymbolId>,
    /// `resource contract`: `dynamic` такого контракта — ресурс.
    pub(crate) resource_contracts: HashSet<SymbolId>,
    /// Проверяется выражение константы: его считает компилятор, поэтому в таблицах `[...]`
    /// можно вызывать функции (`compile_time` — это проверяют эффекты).
    pub(crate) is_in_constant: bool,
    /// Какие типы выполняют какие свои контракты: `extend Circle fulfills Shape`.
    pub(crate) fulfillments: HashSet<(SymbolId, SymbolId)>,
    /// Метод контракта → методы типов, которые его выполняют.
    pub(crate) contract_implementations: HashMap<SymbolId, Vec<SymbolId>>,
    pub(crate) enum_variants: HashMap<SymbolId, Vec<VariantInfo>>,
    pub(crate) functions: HashMap<SymbolId, Signature>,
    pub(crate) distinct_bases: HashMap<SymbolId, Type>,
    pub(crate) alias_targets: HashMap<SymbolId, AliasState>,
    pub(crate) constant_types: HashMap<SymbolId, Type>,
    /// Сколько параметров типа у каждого обобщённого объявления (и встроенного `Array`, `Option`...).
    pub(crate) type_parameter_counts: HashMap<SymbolId, usize>,
    /// Символ параметра типа (`T`) → его владелец и номер.
    pub(crate) type_parameters: HashMap<SymbolId, TypeParameter>,
    pub(crate) type_parameter_names: HashMap<TypeParameter, String>,
    /// Контракты параметров типа: `Comparable` у `T` в `Max<Comparable T>`.
    pub(crate) type_parameter_contracts: HashMap<TypeParameter, Vec<Contract>>,
    /// Где сейчас можно написать текст со значениями (`Console.Print($"{x}")`,
    /// `frame.TextOf($"{x}")`): диапазон этого аргумента.
    pub(crate) template_allowed_at: Option<Span>,
    /// Тексты со значениями в аргументах `Text` (`TypedProgram::temporary_texts`).
    pub(crate) temporary_texts: BTreeSet<Location>,
    /// `frame.NewArray<T>(count)` без заполнителя: массив заполняется нулями типа `T`.
    pub(crate) zero_filled_arrays: BTreeSet<Location>,
    /// Неявное расширение без потерь (синтаксис 1.2): место выражения → целевой примитив.
    /// Lowering вставляет `Convert Exact` там, где узкое значение идёт в широкий тип.
    pub(crate) widening_conversions: BTreeMap<Location, Primitive>,
    /// Лямбда (место) → захваченные локальные символы.
    pub(crate) lambda_captures: BTreeMap<Location, Vec<crate::CapturedVariable>>,
    /// Активные тела лямбд: захваченные символы каждого тела → изменяется ли телом.
    /// Изменение захваченного (`require_changeable`) делает захват `exclusive`; отметка
    /// ставится во всех активных телах, которые захватывают эту переменную (вложенные лямбды).
    pub(crate) lambda_capture_frames: Vec<HashMap<SymbolId, bool>>,
    pub(crate) library: LibraryTypes,
    /// Типы локальных имён: параметров, переменных, переменных циклов и шаблонов.
    pub(crate) local_types: HashMap<SymbolId, Type>,
    /// Можно ли менять значение локального имени.
    pub(crate) local_access: HashMap<SymbolId, Access>,
    /// Символ встроенного типа для каждого примитива: через него ищутся методы (`int64.From`).
    pub(crate) primitive_symbols: HashMap<Primitive, SymbolId>,
    /// Модуль каждого файла: нужен для проверки закрытых методов.
    pub(crate) file_modules: Vec<Option<ModuleId>>,
    pub(crate) expression_types: BTreeMap<Location, Type>,
    pub(crate) call_targets: BTreeMap<Location, SymbolId>,
    pub(crate) field_targets: BTreeMap<Location, (SymbolId, String)>,
    pub(crate) call_type_arguments: BTreeMap<Location, Vec<(TypeParameter, Type)>>,
    /// `try`, который сам оборачивает пришедшую ошибку в единственный вариант ошибки
    /// функции (`FileError` → `LoadError.File(…)`): место `try` → номер варианта.
    pub(crate) try_wrappings: BTreeMap<Location, usize>,
    diagnostics: Vec<Vec<Diagnostic>>,
    pub(crate) current_file: FileId,
    /// Тип результата функции, тело которой сейчас проверяется.
    pub(crate) current_return_type: Type,
    /// Проверяется ли тело `test`/`benchmark`: в них `try` при ошибке проваливает проверку.
    pub(crate) current_is_check: bool,
    /// Регистры каждого блока `registers`.
    pub(crate) registers: HashMap<SymbolId, Vec<RegisterInfo>>,
    /// Сколько блоков `hardware` окружают проверяемый код.
    pub(crate) hardware_depth: usize,
    /// Регионы, отданные внутреннему (`region scratch capacity N in frame`), и имя
    /// внутреннего: пока идёт его блок, ими пользоваться нельзя.
    pub(crate) lent_regions: Vec<(SymbolId, String)>,
    /// Вызовы задач блоков `parallel` (место вызова): только в них можно `split`.
    pub(crate) parallel_calls: std::collections::HashSet<Span>,
    /// Методы `cleanup` и места, где компилятор освобождает ресурсы.
    pub(crate) cleanups: crate::Cleanups,
    /// Ядра видеокарты и размеры их групп потоков.
    pub(crate) kernels: HashMap<SymbolId, Vec<u32>>,
    pub(crate) group_plans: HashMap<SymbolId, crate::GroupPlan>,
    /// Методы-знаки математических типов: (тип, знак, без второго операнда) → методы.
    pub(crate) operator_methods:
        HashMap<(SymbolId, syntax_tree::OverloadedOperator, bool), Vec<SymbolId>>,
    /// `Gpu.Run(ядро, ...)`: место вызова → ядро.
    pub(crate) gpu_runs: BTreeMap<Location, SymbolId>,
    pub(crate) gpu_draws: BTreeMap<Location, (SymbolId, SymbolId)>,
    /// Проверяется тело ядра видеокарты.
    pub(crate) in_kernel: bool,
    /// Проверяется тело шейдера: элементы его `GpuArray` читаются по номеру.
    /// Вершинные шейдеры с данными копий (`vertex(instance: …)`): их рисует
    /// `Gpu.DrawInstances`.
    pub(crate) instanced_shaders: std::collections::HashSet<SymbolId>,
    pub(crate) in_shader: bool,
    /// Шейдеры видеокарты.
    pub(crate) shaders: HashMap<SymbolId, syntax_tree::ShaderStage>,
}

impl<'a> Checker<'a> {
    pub(crate) fn new(files: &'a [ProgramFile<'a>], program: &'a ResolvedProgram) -> Self {
        let mut checker = Checker {
            files,
            program,
            items: HashMap::new(),
            struct_fields: HashMap::new(),
            field_defaults: HashMap::new(),
            private_fields: HashSet::new(),
            resource_types: HashSet::new(),
            resource_contracts: HashSet::new(),
            function_effects: HashMap::new(),
            cursor_methods: BTreeMap::new(),
            is_in_constant: false,
            fulfillments: HashSet::new(),
            contract_implementations: HashMap::new(),
            enum_variants: HashMap::new(),
            functions: HashMap::new(),
            distinct_bases: HashMap::new(),
            alias_targets: HashMap::new(),
            constant_types: HashMap::new(),
            type_parameter_counts: HashMap::new(),
            type_parameters: HashMap::new(),
            type_parameter_names: HashMap::new(),
            type_parameter_contracts: HashMap::new(),
            template_allowed_at: None,
            temporary_texts: BTreeSet::new(),
            zero_filled_arrays: BTreeSet::new(),
            widening_conversions: BTreeMap::new(),
            lambda_captures: BTreeMap::new(),
            lambda_capture_frames: Vec::new(),
            library: LibraryTypes::default(),
            local_types: HashMap::new(),
            local_access: HashMap::new(),
            primitive_symbols: HashMap::new(),
            file_modules: files
                .iter()
                .enumerate()
                .map(|(index, _)| {
                    program
                        .modules
                        .iter()
                        .position(|module| module.files.contains(&FileId(index)))
                        .map(ModuleId)
                })
                .collect(),
            expression_types: BTreeMap::new(),
            call_targets: BTreeMap::new(),
            field_targets: BTreeMap::new(),
            call_type_arguments: BTreeMap::new(),
            try_wrappings: BTreeMap::new(),
            diagnostics: files.iter().map(|_| Vec::new()).collect(),
            current_file: FileId(0),
            current_return_type: Type::void(),
            current_is_check: false,
            registers: HashMap::new(),
            hardware_depth: 0,
            lent_regions: Vec::new(),
            parallel_calls: std::collections::HashSet::new(),
            cleanups: crate::Cleanups::default(),
            kernels: HashMap::new(),
            group_plans: HashMap::new(),
            operator_methods: HashMap::new(),
            gpu_runs: BTreeMap::new(),
            gpu_draws: BTreeMap::new(),
            in_kernel: false,
            in_shader: false,
            instanced_shaders: std::collections::HashSet::new(),
            shaders: HashMap::new(),
        };
        checker.declare_library_types();
        checker
    }

    /// Встроенные библиотечные типы: сколько у них параметров и какие варианты у `Option`.
    fn declare_library_types(&mut self) {
        for (index, symbol) in self.program.symbols.iter().enumerate() {
            if symbol.location.is_some() {
                continue;
            }
            let symbol_id = SymbolId(index);
            if symbol.kind == SymbolKind::BuiltinType
                && let Some(primitive) = Primitive::from_name(&symbol.name)
            {
                self.primitive_symbols.insert(primitive, symbol_id);
            }
            let parameter_count = match symbol.name.as_str() {
                "Array" => {
                    self.library.array = Some(symbol_id);
                    1
                }
                "Columns" => {
                    self.library.columns = Some(symbol_id);
                    1
                }
                "Result" => {
                    self.library.result = Some(symbol_id);
                    2
                }
                "Text" => {
                    self.library.text = Some(symbol_id);
                    0
                }
                "TextCharacters" => {
                    self.library.text_characters = Some(symbol_id);
                    0
                }
                "TextError" => {
                    self.library.text_error = Some(symbol_id);
                    0
                }
                "Option" => {
                    self.library.option = Some(symbol_id);
                    1
                }
                "Region" => {
                    self.library.region = Some(symbol_id);
                    0
                }
                "Atomic" => {
                    self.library.atomic = Some(symbol_id);
                    1
                }
                "MemoryError" => {
                    self.library.memory_error = Some(symbol_id);
                    0
                }
                "Console" => {
                    self.library.console = Some(symbol_id);
                    0
                }
                "Hash" => {
                    self.library.hash = Some(symbol_id);
                    0
                }
                "Benchmark" => {
                    self.library.benchmark = Some(symbol_id);
                    0
                }
                "Port" => {
                    self.library.port = Some(symbol_id);
                    0
                }
                "File" => {
                    self.library.file = Some(symbol_id);
                    0
                }
                "FileError" => {
                    self.library.file_error = Some(symbol_id);
                    0
                }
                "Clock" => {
                    self.library.clock = Some(symbol_id);
                    0
                }
                "Gpu" => {
                    self.library.gpu = Some(symbol_id);
                    0
                }
                "GpuError" => {
                    self.library.gpu_error = Some(symbol_id);
                    0
                }
                "Screen" => {
                    self.library.screen = Some(symbol_id);
                    0
                }
                "ScreenError" => {
                    self.library.screen_error = Some(symbol_id);
                    0
                }
                "Key" => {
                    self.library.key = Some(symbol_id);
                    0
                }
                "AudioOutput" => {
                    self.library.audio_output = Some(symbol_id);
                    0
                }
                "Network" => {
                    self.library.network = Some(symbol_id);
                    0
                }
                "AudioError" => {
                    self.library.audio_error = Some(symbol_id);
                    0
                }
                "Gamepad" => {
                    self.library.gamepad = Some(symbol_id);
                    0
                }
                "GamepadButton" => {
                    self.library.gamepad_button = Some(symbol_id);
                    0
                }
                // Массив в памяти видеокарты — ресурс: освобождается сам, когда кончается
                // владелец.
                "GpuArray" => {
                    self.library.gpu_array = Some(symbol_id);
                    self.resource_types.insert(symbol_id);
                    if let Some(&release) = self
                        .program
                        .methods
                        .get(&symbol_id)
                        .and_then(|methods| methods.get("Release"))
                    {
                        self.cleanups.methods.insert(symbol_id, release);
                    }
                    1
                }
                // Массив счётчиков видеокарты — тоже ресурс.
                "GpuArrayAtomic" => {
                    self.library.gpu_atomic_array = Some(symbol_id);
                    self.resource_types.insert(symbol_id);
                    if let Some(&release) = self
                        .program
                        .methods
                        .get(&symbol_id)
                        .and_then(|methods| methods.get("Release"))
                    {
                        self.cleanups.methods.insert(symbol_id, release);
                    }
                    1
                }
                // Текстура видеокарты — тоже ресурс.
                "GpuTexture" | "GpuTextureFloat" => {
                    if symbol.name == "GpuTexture" {
                        self.library.gpu_texture = Some(symbol_id);
                    } else {
                        self.library.gpu_float_texture = Some(symbol_id);
                    }
                    self.resource_types.insert(symbol_id);
                    if let Some(&release) = self
                        .program
                        .methods
                        .get(&symbol_id)
                        .and_then(|methods| methods.get("Release"))
                    {
                        self.cleanups.methods.insert(symbol_id, release);
                    }
                    0
                }
                // Буфер глубины рисования — тоже ресурс.
                "GpuDepthBuffer" => {
                    self.library.gpu_depth_buffer = Some(symbol_id);
                    self.resource_types.insert(symbol_id);
                    if let Some(&release) = self
                        .program
                        .methods
                        .get(&symbol_id)
                        .and_then(|methods| methods.get("Release"))
                    {
                        self.cleanups.methods.insert(symbol_id, release);
                    }
                    0
                }
                // Значения всех потоков группы (`thread.ShareWithGroup(value)`).
                "GroupValues" => {
                    self.library.group_values = Some(symbol_id);
                    1
                }
                // Номер потока ядра (все поля — `uint32`).
                "GpuThread" => {
                    self.library.gpu_thread = Some(symbol_id);
                    let fields = ["index", "x", "y", "z", "localIndex", "groupIndex"]
                        .iter()
                        .map(|name| {
                            FieldInfo::new(
                                Some((*name).to_string()),
                                Type::Primitive(Primitive::UInt32),
                            )
                        })
                        .collect();
                    self.struct_fields.insert(symbol_id, fields);
                    0
                }
                // Что процессор кладёт в стек при прерывании (x86-64): адрес команды,
                // сегмент кода, флаги, указатель стека, сегмент стека.
                "InterruptFrame" => {
                    self.library.interrupt_frame = Some(symbol_id);
                    let fields = [
                        "instructionPointer",
                        "codeSegment",
                        "flags",
                        "stackPointer",
                        "stackSegment",
                    ]
                    .iter()
                    .map(|name| {
                        FieldInfo::new(
                            Some((*name).to_string()),
                            Type::Primitive(Primitive::UInt64),
                        )
                    })
                    .collect();
                    self.struct_fields.insert(symbol_id, fields);
                    0
                }
                // Память устройства — ресурс: один владелец, `Release` забирает её.
                "RegionDma" => {
                    self.library.dma_region = Some(symbol_id);
                    self.resource_types.insert(symbol_id);
                    // Забытая память устройства возвращается системе сама.
                    if let Some(&release) = self
                        .program
                        .methods
                        .get(&symbol_id)
                        .and_then(|methods| methods.get("Release"))
                    {
                        self.cleanups.methods.insert(symbol_id, release);
                    }
                    0
                }
                "Test" => {
                    self.library.test = Some(symbol_id);
                    0
                }
                "Trace" => {
                    self.library.trace = Some(symbol_id);
                    0
                }
                "WaitError" => {
                    self.library.wait_error = Some(symbol_id);
                    0
                }
                "Processor" => {
                    self.library.processor = Some(symbol_id);
                    0
                }
                "DeviceRegisters" => {
                    self.library.device_registers = Some(symbol_id);
                    1
                }
                _ => 0,
            };
            if symbol.kind == SymbolKind::BuiltinType || symbol.kind == SymbolKind::Enum {
                self.type_parameter_counts
                    .insert(symbol_id, parameter_count);
            }
        }

        if let Some(option) = self.library.option {
            let parameter = TypeParameter {
                owner: option,
                index: 0,
            };
            self.type_parameter_names.insert(parameter, "T".to_string());
            let mut variants = Vec::new();
            for (index, symbol) in self.program.symbols.iter().enumerate() {
                if symbol.kind
                    == (SymbolKind::EnumVariant {
                        enumeration: option,
                    })
                {
                    let payload = if symbol.name == "Some" {
                        vec![FieldInfo::new(None, Type::Parameter(parameter))]
                    } else {
                        Vec::new()
                    };
                    variants.push(VariantInfo {
                        symbol: SymbolId(index),
                        name: symbol.name.clone(),
                        payload,
                    });
                }
            }
            self.enum_variants.insert(option, variants);
        }

        // `Result<T, E>` разбирается в `match` как перечисление: `Ok(T)` и `Error(E)`.
        if let Some(result) = self.library.result {
            let mut variants = Vec::new();
            for (index, symbol) in self.program.symbols.iter().enumerate() {
                if symbol.kind
                    == (SymbolKind::EnumVariant {
                        enumeration: result,
                    })
                {
                    let parameter = TypeParameter {
                        owner: result,
                        index: usize::from(symbol.name == "Error"),
                    };
                    variants.push(VariantInfo {
                        symbol: SymbolId(index),
                        name: symbol.name.clone(),
                        payload: vec![FieldInfo::new(None, Type::Parameter(parameter))],
                    });
                }
            }
            // Порядок как в раскладке IR: сначала `Ok`, затем `Error`.
            variants.sort_by_key(|variant| variant.name != "Ok");
            for (index, name) in ["T", "E"].iter().enumerate() {
                self.type_parameter_names.insert(
                    TypeParameter {
                        owner: result,
                        index,
                    },
                    (*name).to_string(),
                );
            }
            self.enum_variants.insert(result, variants);
        }

        // Варианты `MemoryError`, `WaitError` и `TextError` без данных; у `NewArray` один
        // параметр типа — тип элемента.
        for memory_error in [
            self.library.memory_error,
            self.library.wait_error,
            self.library.text_error,
            self.library.file_error,
            self.library.gpu_error,
            self.library.screen_error,
            self.library.key,
            self.library.audio_error,
            self.library.gamepad_button,
        ]
        .into_iter()
        .flatten()
        {
            let variants = self
                .program
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, symbol)| {
                    symbol.kind
                        == (SymbolKind::EnumVariant {
                            enumeration: memory_error,
                        })
                })
                .map(|(index, symbol)| VariantInfo {
                    symbol: SymbolId(index),
                    name: symbol.name.clone(),
                    payload: Vec::new(),
                })
                .collect();
            self.enum_variants.insert(memory_error, variants);
        }
        if let Some(region) = self.library.region
            && let Some(methods) = self.program.methods.get(&region)
        {
            for method in methods.values() {
                let parameter = TypeParameter {
                    owner: *method,
                    index: 0,
                };
                self.type_parameter_names.insert(parameter, "T".to_string());
            }
        }
    }

    pub(crate) fn finish(mut self) -> TypedProgram {
        for file_diagnostics in &mut self.diagnostics {
            file_diagnostics.sort_by_key(|diagnostic| diagnostic.span.start);
        }
        TypedProgram {
            expression_types: self.expression_types,
            call_targets: self.call_targets,
            field_targets: self.field_targets,
            call_type_arguments: self.call_type_arguments,
            try_wrappings: self.try_wrappings,
            zero_filled_arrays: self.zero_filled_arrays,
            widening_conversions: self.widening_conversions,
            lambda_captures: self.lambda_captures,
            type_parameter_names: self.type_parameter_names,
            struct_fields: self.struct_fields,
            field_defaults: self.field_defaults,
            enum_variants: self.enum_variants,
            functions: self.functions,
            distinct_bases: self.distinct_bases,
            constant_types: self.constant_types,
            local_types: self.local_types,
            type_parameters: self.type_parameters,
            registers: self.registers,
            contract_implementations: self.contract_implementations,
            cursor_methods: self.cursor_methods,
            cleanups: self.cleanups,
            array_symbol: self.library.array,
            resource_contracts: self.resource_contracts,
            kernels: self.kernels,
            group_plans: self.group_plans,
            gpu_runs: self.gpu_runs,
            gpu_draws: self.gpu_draws,
            shaders: self.shaders,
            temporary_texts: self.temporary_texts,
            diagnostics: self.diagnostics,
        }
    }

    // ----- Сообщения и места -----

    pub(crate) fn error(&mut self, code: Code, span: Span, message: String, help: Option<String>) {
        let mut diagnostic = Diagnostic::error(code, message, span);
        if let Some(help) = help {
            diagnostic = diagnostic.with_help(help);
        }
        self.diagnostics[self.current_file.0].push(diagnostic);
    }

    pub(crate) fn warning(
        &mut self,
        code: Code,
        span: Span,
        message: String,
        help: Option<String>,
    ) {
        let mut diagnostic = Diagnostic::warning(code, message, span);
        if let Some(help) = help {
            diagnostic = diagnostic.with_help(help);
        }
        self.diagnostics[self.current_file.0].push(diagnostic);
    }

    /// Ошибка «ожидался один тип, а получен другой».
    pub(crate) fn report_type_mismatch(&mut self, span: Span, expected: &Type, actual: &Type) {
        let message = format!(
            "expected `{}`, found `{}`",
            self.describe(expected),
            self.describe(actual)
        );
        let help = (self.is_numeric(expected) && self.is_numeric(actual)).then(|| {
            "only lossless widening is implicit; convert explicitly with `From`/`FromChecked`"
                .to_string()
        });
        self.error(codes::TYPE_MISMATCH, span, message, help);
    }

    pub(crate) fn location(&self, span: Span) -> Location {
        Location {
            file: self.current_file,
            span,
        }
    }

    /// Что анализ имён узнал об имени в этом месте текущего файла.
    pub(crate) fn resolution(&self, span: Span) -> Option<&'a Resolution> {
        self.program.resolutions.get(&self.location(span))
    }

    /// Символ, на который ссылается имя в этом месте (или который в нём объявлен).
    pub(crate) fn symbol_at(&self, span: Span) -> Option<SymbolId> {
        match self.resolution(span)? {
            Resolution::Declaration(symbol) | Resolution::Reference(symbol) => Some(*symbol),
            _ => None,
        }
    }

    pub(crate) fn symbol_name(&self, symbol: SymbolId) -> &'a str {
        &self.program.symbol(symbol).name
    }

    pub(crate) fn symbol_kind(&self, symbol: SymbolId) -> SymbolKind {
        self.program.symbol(symbol).kind
    }

    // ----- Названия типов -----

    pub(crate) fn describe(&self, value_type: &Type) -> String {
        describe_type(self.program, &self.type_parameter_names, value_type)
    }

    pub(crate) fn text_type(&self) -> Type {
        self.library.text.map_or(Type::Error, |symbol| Type::Named {
            symbol,
            arguments: Vec::new(),
        })
    }

    /// `Result<value, error>`, если тип — встроенный `Result`.
    pub(crate) fn result_parts(&self, value_type: &Type) -> Option<(Type, Type)> {
        match value_type {
            Type::Named { symbol, arguments }
                if Some(*symbol) == self.library.result && arguments.len() == 2 =>
            {
                Some((arguments[0].clone(), arguments[1].clone()))
            }
            _ => None,
        }
    }

    /// Тип элемента массива `Array<T>`.
    pub(crate) fn array_element(&self, value_type: &Type) -> Option<Type> {
        match value_type {
            Type::Named { symbol, arguments }
                if Some(*symbol) == self.library.array && arguments.len() == 1 =>
            {
                Some(arguments[0].clone())
            }
            _ => None,
        }
    }

    /// Тип элемента `Columns<T>` (структура, поля которой лежат столбцами).
    pub(crate) fn columns_element(&self, value_type: &Type) -> Option<Type> {
        match value_type {
            Type::Named { symbol, arguments }
                if Some(*symbol) == self.library.columns && arguments.len() == 1 =>
            {
                Some(arguments[0].clone())
            }
            _ => None,
        }
    }

    /// Можно ли хранить структуру столбцами: это структура без ресурсов и без поля `count`
    /// (`particles.count` — число элементов). Иначе — что не так.
    pub(crate) fn columns_problem(&self, element: &Type) -> Option<String> {
        let Type::Named { symbol, .. } = element else {
            return Some(format!(
                "`Columns` stores the fields of a struct, and `{}` is not a struct",
                self.describe(element)
            ));
        };
        if self.symbol_kind(*symbol) != SymbolKind::Struct {
            return Some(format!(
                "`Columns` stores the fields of a struct, and `{}` is not a struct",
                self.describe(element)
            ));
        }
        // Поля ещё не разобраны (структура объявлена позже) — проверка у `NewColumns`.
        let fields = self.struct_fields.get(symbol)?;
        if self.resource_types.contains(symbol) {
            return Some(format!(
                "`{}` holds a resource; `Columns` stores only plain values",
                self.describe(element)
            ));
        }
        if fields
            .iter()
            .any(|field| field.name.as_deref() == Some("count"))
        {
            return Some(format!(
                "`{}` has a field `count`, but `particles.count` of `Columns` is the number of elements",
                self.describe(element)
            ));
        }
        None
    }

    // ----- Классификация типов -----

    /// Тип, который стоит за `distinct`-типом (через все уровни). Операции `distinct`-типа —
    /// это операции его основы.
    pub(crate) fn underlying(&self, value_type: &Type) -> Type {
        let mut current = value_type.clone();
        // Циклы `distinct`-типов отсекаются при сборе объявлений, ограничение — страховка.
        for _ in 0..64 {
            match &current {
                Type::Named { symbol, arguments } if self.distinct_bases.contains_key(symbol) => {
                    current = self.distinct_bases[symbol].substitute(*symbol, arguments);
                }
                _ => return current,
            }
        }
        Type::Error
    }

    pub(crate) fn underlying_primitive(&self, value_type: &Type) -> Option<Primitive> {
        match self.underlying(value_type) {
            Type::Primitive(primitive) => Some(primitive),
            _ => None,
        }
    }

    pub(crate) fn is_numeric(&self, value_type: &Type) -> bool {
        self.underlying_primitive(value_type)
            .is_some_and(|primitive| primitive.is_integer() || primitive.is_float())
    }

    pub(crate) fn contract_name(&self, contract: Contract) -> String {
        match contract {
            Contract::User(symbol) => self.symbol_name(symbol).to_string(),
            builtin => builtin.builtin_name().unwrap_or_default().to_string(),
        }
    }

    /// Контракты параметра типа (если значение — параметр типа): `<Comparable + Shape T>`.
    pub(crate) fn contracts_of(&self, value_type: &Type) -> &[Contract] {
        match value_type {
            Type::Parameter(parameter) => self
                .type_parameter_contracts
                .get(parameter)
                .map_or(&[], Vec::as_slice),
            _ => &[],
        }
    }

    pub(crate) fn parameter_has(&self, value_type: &Type, contract: Contract) -> bool {
        self.contracts_of(value_type)
            .iter()
            .any(|own| own.includes(contract))
    }

    /// Подходит ли тип под контракт.
    pub(crate) fn satisfies(&self, value_type: &Type, contract: Contract) -> bool {
        match value_type {
            Type::Error => true,
            Type::Parameter(_) => self.parameter_has(value_type, contract),
            _ => match contract {
                Contract::Equatable => self.supports_equality(value_type),
                Contract::Comparable => self.supports_ordering(value_type),
                Contract::Number => self.is_numeric(value_type),
                Contract::Hashable => self.supports_hashing(value_type),
                Contract::User(contract) => match value_type {
                    Type::Named { symbol, .. } => self.fulfillments.contains(&(*symbol, contract)),
                    _ => false,
                },
            },
        }
    }

    /// Проверяет контракты параметров типа после подстановки: `Max<Point>` при `<Comparable T>`.
    pub(crate) fn check_contracts(
        &mut self,
        values: &[(TypeParameter, Type)],
        span: Span,
        owner_name: &str,
    ) {
        for (parameter, value) in values {
            // Обобщённый код копирует свои значения (`let x = values[i]`), поэтому ресурс
            // в него не попадает. Исключение — `Option` и `Result`: они только несут
            // значение, а владельца проверяет проверка ресурсов.
            // `Array<Option<GpuTexture>>` и `frame.NewArray(count, Option.None)` — массив
            // ресурсов: элементы только одалживаются на месте и забираются `Take`.
            let is_array_of_resources = Some(parameter.owner) == self.library.array
                || (self.symbol_name(parameter.owner) == "NewArray"
                    && matches!(self.symbol_kind(parameter.owner), SymbolKind::Method { owner }
                        if Some(owner) == self.library.region));
            if self.is_resource(value)
                && Some(parameter.owner) != self.library.option
                && Some(parameter.owner) != self.library.result
                && !is_array_of_resources
            {
                let message = format!(
                    "`{}` is a resource, so it cannot be a type argument of `{owner_name}`",
                    self.describe(value),
                );
                self.error(codes::INVALID_TYPE_ARGUMENT,
                    span,
                    message,
                    Some(
                        "generic code may copy its values, and a resource has one owner; only `Option`, `Result` and `Array` can carry a resource"
                            .to_string(),
                    ),
                );
                continue;
            }
            let contracts = self
                .type_parameter_contracts
                .get(parameter)
                .cloned()
                .unwrap_or_default();
            let Some(contract) = contracts
                .into_iter()
                .find(|contract| !self.satisfies(value, *contract))
            else {
                continue;
            };
            let parameter_name = self
                .type_parameter_names
                .get(parameter)
                .cloned()
                .unwrap_or_else(|| "?".to_string());
            let contract_name = self.contract_name(contract);
            let message = format!(
                "`{}` is not `{contract_name}`, which `{parameter_name}` of `{owner_name}` requires",
                self.describe(value),
            );
            let help = match contract {
                Contract::User(_) => format!(
                    "add `fulfills {contract_name}` to an `extend {}` block and write its methods",
                    self.describe(value)
                ),
                _ => format!("`{contract_name}` types are {}", contract.suitable_types()),
            };
            self.error(codes::CONTRACT_NOT_FULFILLED, span, message, Some(help));
        }
    }

    /// Можно ли применить `+ - * /` (и `%`, если `allow_remainder`).
    pub(crate) fn supports_arithmetic(&self, value_type: &Type, allow_remainder: bool) -> bool {
        if matches!(value_type, Type::Parameter(_)) {
            return self.parameter_has(value_type, Contract::Number);
        }
        self.underlying_primitive(value_type)
            .is_some_and(|primitive| {
                primitive.is_integer()
                    || primitive.is_float()
                    || (primitive.is_vector() && !allow_remainder)
            })
    }

    pub(crate) fn is_integer(&self, value_type: &Type) -> bool {
        self.underlying_primitive(value_type)
            .is_some_and(Primitive::is_integer)
    }

    pub(crate) fn supports_negation(&self, value_type: &Type) -> bool {
        self.underlying_primitive(value_type)
            .is_some_and(|primitive| {
                (primitive.is_integer() && !primitive.is_unsigned_integer())
                    || primitive.is_float()
                    || primitive.is_vector()
            })
    }

    pub(crate) fn supports_ordering(&self, value_type: &Type) -> bool {
        if matches!(value_type, Type::Parameter(_)) {
            return self.parameter_has(value_type, Contract::Comparable);
        }
        // Текст упорядочен по байтам UTF-8 — это и порядок кодов Unicode.
        self.is_numeric(value_type) || self.is_text(value_type)
    }

    /// Ресурс ли значение этого типа: `resource`-тип, `distinct` над ним или `Option` и
    /// `Result`, которые несут ресурс.
    pub(crate) fn is_resource(&self, value_type: &Type) -> bool {
        match self.underlying(value_type) {
            Type::Named { symbol, arguments } => {
                self.resource_types.contains(&symbol)
                    || ((Some(symbol) == self.library.option
                        || Some(symbol) == self.library.result
                        || Some(symbol) == self.library.array)
                        && arguments.iter().any(|argument| self.is_resource(argument)))
            }
            Type::Dynamic(contract) => self.resource_contracts.contains(&contract),
            _ => false,
        }
    }

    /// Тип элементов `GpuArray<T>`.
    pub(crate) fn gpu_array_element(&self, value_type: &Type) -> Option<Type> {
        match self.underlying(value_type) {
            Type::Named { symbol, arguments } if Some(symbol) == self.library.gpu_array => {
                arguments.into_iter().next()
            }
            _ => None,
        }
    }

    /// Тип значений `GroupValues<T>`.
    pub(crate) fn group_values_element(&self, value_type: &Type) -> Option<Type> {
        match self.underlying(value_type) {
            Type::Named { symbol, arguments } if Some(symbol) == self.library.group_values => {
                arguments.into_iter().next()
            }
            _ => None,
        }
    }

    /// `GpuTexture` или `GpuTextureFloat`.
    pub(crate) fn is_gpu_texture(&self, value_type: &Type) -> bool {
        matches!(self.underlying(value_type), Type::Named { symbol, .. }
            if Some(symbol) == self.library.gpu_texture
                || Some(symbol) == self.library.gpu_float_texture)
    }

    /// Тип элементов `GpuArrayAtomic<T>`.
    pub(crate) fn gpu_atomic_array_element(&self, value_type: &Type) -> Option<Type> {
        match self.underlying(value_type) {
            Type::Named { symbol, arguments } if Some(symbol) == self.library.gpu_atomic_array => {
                arguments.into_iter().next()
            }
            _ => None,
        }
    }

    /// Нужно ли значение освобождать (`TypedProgram::needs_cleanup`).
    pub(crate) fn needs_cleanup(&self, value_type: &Type) -> bool {
        crate::cleanup_needed(
            &crate::TypeTables {
                cleanup_methods: &self.cleanups.methods,
                distinct_bases: &self.distinct_bases,
                struct_fields: &self.struct_fields,
                enum_variants: &self.enum_variants,
                array_symbol: self.library.array,
                resource_contracts: &self.resource_contracts,
            },
            &self.underlying(value_type),
            0,
        )
    }

    pub(crate) fn is_text(&self, value_type: &Type) -> bool {
        matches!(self.underlying(value_type), Type::Named { symbol, .. } if Some(symbol) == self.library.text)
    }

    /// Можно ли сравнивать на равенство: примитивы, текст, а также структуры и перечисления,
    /// все поля и данные вариантов которых сравниваются (сравнение — по полям). Массивы
    /// не сравниваются: неясно, что сравнивать — ручки или элементы.
    pub(crate) fn supports_equality(&self, value_type: &Type) -> bool {
        self.supports_equality_within(value_type, 0)
    }

    /// Есть ли у значения отпечаток `Hash.Of`: целые, `boolean`, `Text`, `distinct` над
    /// ними, структуры и перечисления из таких частей. Дробных нет: `0.0 == -0.0`, но биты
    /// разные, а `NaN != NaN`.
    pub(crate) fn supports_hashing(&self, value_type: &Type) -> bool {
        self.supports_hashing_within(value_type, 0)
    }

    fn supports_hashing_within(&self, value_type: &Type, depth: usize) -> bool {
        if depth > 32 {
            return false;
        }
        match self.underlying(value_type) {
            Type::Error => true,
            parameter @ Type::Parameter(_) => self.parameter_has(&parameter, Contract::Hashable),
            Type::Primitive(primitive) => primitive.is_integer() || primitive == Primitive::Boolean,
            Type::Named { symbol, arguments } => {
                if Some(symbol) == self.library.text {
                    return true;
                }
                if let Some(fields) = self.struct_fields.get(&symbol) {
                    return fields.iter().all(|field| {
                        let field_type = field.field_type.substitute(symbol, &arguments);
                        self.supports_hashing_within(&field_type, depth + 1)
                    });
                }
                self.enum_variants.get(&symbol).is_some_and(|variants| {
                    variants.iter().all(|variant| {
                        variant.payload.iter().all(|field| {
                            let field_type = field.field_type.substitute(symbol, &arguments);
                            self.supports_hashing_within(&field_type, depth + 1)
                        })
                    })
                })
            }
            _ => false,
        }
    }

    fn supports_equality_within(&self, value_type: &Type, depth: usize) -> bool {
        // Тип, содержащий сам себя, — уже ошибка; глубина не даёт зациклиться на нём.
        if depth > 32 {
            return false;
        }
        match self.underlying(value_type) {
            Type::Error => true,
            parameter @ Type::Parameter(_) => self.parameter_has(&parameter, Contract::Equatable),
            Type::Primitive(primitive) => primitive != Primitive::Void,
            Type::Named { symbol, arguments } => {
                if Some(symbol) == self.library.text {
                    return true;
                }
                if let Some(fields) = self.struct_fields.get(&symbol) {
                    return fields.iter().all(|field| {
                        let field_type = field.field_type.substitute(symbol, &arguments);
                        self.supports_equality_within(&field_type, depth + 1)
                    });
                }
                self.enum_variants.get(&symbol).is_some_and(|variants| {
                    variants.iter().all(|variant| {
                        variant.payload.iter().all(|field| {
                            let field_type = field.field_type.substitute(symbol, &arguments);
                            self.supports_equality_within(&field_type, depth + 1)
                        })
                    })
                })
            }
            _ => false,
        }
    }

    pub(crate) fn is_type_parameter(&self, value_type: &Type) -> bool {
        matches!(value_type, Type::Parameter(_))
    }
}

/// Название типа для человека: `int32`, `Array<Projectile>`, `T`.
pub(crate) fn describe_type(
    program: &ResolvedProgram,
    type_parameter_names: &HashMap<TypeParameter, String>,
    value_type: &Type,
) -> String {
    match value_type {
        Type::Primitive(primitive) => primitive.name().to_string(),
        Type::Named { symbol, arguments } => {
            let name = &program.symbol(*symbol).name;
            if arguments.is_empty() {
                name.clone()
            } else {
                let arguments: Vec<String> = arguments
                    .iter()
                    .map(|argument| describe_type(program, type_parameter_names, argument))
                    .collect();
                format!("{name}<{}>", arguments.join(", "))
            }
        }
        Type::Parameter(parameter) => type_parameter_names
            .get(parameter)
            .cloned()
            .unwrap_or_else(|| "?".to_string()),
        Type::Range(bound) => format!(
            "Range<{}>",
            describe_type(program, type_parameter_names, bound)
        ),
        Type::RegisterValue { block, .. } => {
            format!("value of a `{}` register", program.symbol(*block).name)
        }
        Type::Dynamic(contract) => format!("dynamic {}", program.symbol(*contract).name),
        Type::Function(function) => {
            let parameters: Vec<String> = function
                .parameters
                .iter()
                .map(|(passing, parameter)| {
                    let described = describe_type(program, type_parameter_names, parameter);
                    match passing {
                        Some(passing) => format!("{} {described}", passing.keyword()),
                        None => described,
                    }
                })
                .collect();
            format!(
                "{}function {}({})",
                function.effects.words(),
                describe_type(program, type_parameter_names, &function.return_type),
                parameters.join(", ")
            )
        }
        Type::Error => "{unknown}".to_string(),
    }
}
