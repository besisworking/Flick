//! Выполнение функций IR.

use std::fmt;
use std::rc::Rc;

use intermediate_representation::arithmetic::{
    self, ArithmeticFailure, Number, convert_number, round_float,
};
use intermediate_representation::text_format;
use intermediate_representation::{
    ArithmeticMode, AudioRequest, BinaryOperator, BlockId, ClockReading, Comparison, Constant,
    ConversionMode, DataLayout, EnumId, Function, FunctionId, IntegerType, IrType, MathFunction,
    Module, NetworkRequest, Operation, ScreenRequest, Terminator, TrapCode, UnaryOperator, ValueId,
};

use crate::value::{Address, Value};

/// Условные адреса входов обработчиков прерываний в интерпретаторе.
const INTERPRETER_INTERRUPT_ENTRIES: i128 = 0x7F00_0000_0000;

/// Остановка программы. В языке это определённое поведение, а не «что получится».
#[derive(Debug, Clone, PartialEq)]
pub enum Trap {
    Overflow {
        operation: &'static str,
    },
    DivisionByZero,
    ShiftTooLarge {
        amount: i128,
        bits: u32,
    },
    IndexOutOfBounds {
        index: i128,
        count: usize,
    },
    SliceOutOfBounds {
        start: i128,
        end: i128,
        count: usize,
    },
    UnreachableReached {
        function: String,
    },
    UninitializedRead,
    /// Граница части текста попала внутрь символа UTF-8.
    TextSplitsCharacter {
        position: i128,
    },
    TooManySteps,
    /// Цикл прошёл больше раз, чем обещал `maximum_iterations`.
    IterationLimitExceeded,
    /// Чтение или запись за пределами памяти устройства.
    DeviceAccessOutOfBounds,
    /// Точка за краем текстуры видеокарты.
    PointOutsideTexture,
    /// Внутренний регион не поместился в остаток своего региона.
    RegionFull,
    /// Массивы `split` одной задачи разной длины.
    SplitLengthsDiffer,
    /// Число не помещается в битовое поле регистра устройства.
    BitFieldOverflow,
    /// Не сбылось ожидание проверки (`Test.Expect`).
    ExpectationFailed,
    TooDeepRecursion,
    /// Ошибка в самом IR (её не должен пропускать компилятор).
    MalformedProgram(String),
    /// Ассемблерная вставка: её команды выполняет только процессор (машинный код своего
    /// генератора), интерпретатор их не изображает.
    AssemblyNeedsMachineCode,
    /// `flick trace --limit N`: набрано N отметок `Trace.Hit()` — машина остановлена
    /// по просьбе смотрящего, это не ошибка программы.
    TraceLimitReached,
}

/// Отладочная отметка (`Trace.Hit()` / `Trace.Value(label, value)`), записанная машиной
/// с включённым `enable_trace`. Значение уже показано видом литерала Flick.
#[derive(Debug, Clone)]
pub struct TraceEvent {
    /// Место отметки в тексте программы (`файл:строка:столбец`), если известно.
    pub place: Option<String>,
    /// Подпись значения; у отметки «дошло сюда» — пустая.
    pub label: String,
    /// Показанное значение; `None` — отметка «исполнение дошло сюда».
    pub value: Option<String>,
}

impl fmt::Display for Trap {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Trap::Overflow { operation } => write!(formatter, "integer overflow in `{operation}`"),
            Trap::DivisionByZero => write!(formatter, "division by zero"),
            Trap::ShiftTooLarge { amount, bits } => {
                write!(formatter, "shift by {amount} in a {bits}-bit number")
            }
            Trap::IndexOutOfBounds { index, count } => {
                write!(
                    formatter,
                    "index {index} is outside an array of {count} elements"
                )
            }
            Trap::SliceOutOfBounds { start, end, count } => write!(
                formatter,
                "slice {start}..{end} is outside an array of {count} elements"
            ),
            Trap::UnreachableReached { function } => {
                write!(
                    formatter,
                    "reached code that should be unreachable in `{function}`"
                )
            }
            Trap::UninitializedRead => write!(formatter, "read of memory that was never written"),
            Trap::TextSplitsCharacter { position } => write!(
                formatter,
                "a text part starts or ends inside a character (byte {position})"
            ),
            Trap::TooManySteps => write!(formatter, "the program ran for too many steps"),
            Trap::DeviceAccessOutOfBounds => {
                write!(formatter, "an access outside the device memory")
            }
            Trap::PointOutsideTexture => {
                write!(formatter, "a point outside a texture or a depth buffer")
            }
            Trap::SplitLengthsDiffer => write!(
                formatter,
                "the arrays split between the pieces of a `parallel` task have different lengths"
            ),
            Trap::RegionFull => write!(
                formatter,
                "an inner region does not fit into the rest of its parent region"
            ),
            Trap::IterationLimitExceeded => {
                write!(
                    formatter,
                    "a loop ran more times than its `maximum_iterations`"
                )
            }
            Trap::BitFieldOverflow => write!(
                formatter,
                "a number does not fit a bit field of a device register"
            ),
            Trap::ExpectationFailed => write!(formatter, "an expectation of a test failed"),
            Trap::TooDeepRecursion => write!(formatter, "calls are nested too deeply"),
            Trap::MalformedProgram(message) => write!(formatter, "malformed IR: {message}"),
            Trap::TraceLimitReached => write!(formatter, "the trace limit is reached"),
            Trap::AssemblyNeedsMachineCode => write!(
                formatter,
                "`assembly` runs only in machine code (`flick run` without `--interpreter`)"
            ),
        }
    }
}

/// Вызов функции, который ещё идёт: где он остановился и куда отдать ответ.
struct Frame<'module> {
    function: &'module Function,
    values: Vec<Option<Value>>,
    block: BlockId,
    /// Номер следующей команды блока.
    position: usize,
    /// Куда вызывающий кладёт ответ (у первого вызова задачи — некуда).
    result: Option<ValueId>,
}

impl<'module> Frame<'module> {
    fn new(function: &'module Function, arguments: Vec<Value>, result: Option<ValueId>) -> Self {
        let mut values = vec![None; function.value_types.len()];
        if let Some(entry) = function.blocks.first() {
            for (parameter, argument) in entry.parameters.iter().zip(arguments) {
                values[parameter.0] = Some(argument);
            }
        }
        Frame {
            function,
            values,
            block: BlockId(0),
            position: 0,
            result,
        }
    }

    /// Переход в блок `target` с его параметрами.
    fn enter(&mut self, target: BlockId, arguments: Vec<Value>) -> Result<(), Trap> {
        let block = self
            .function
            .blocks
            .get(target.0)
            .ok_or_else(|| Trap::MalformedProgram("no such block".to_string()))?;
        for (parameter, argument) in block.parameters.iter().zip(arguments) {
            self.values[parameter.0] = Some(argument);
        }
        self.block = target;
        self.position = 0;
        Ok(())
    }
}

/// Задача `parallel` (или сам первый вызов): свой стек вызовов.
struct Task<'module> {
    frames: Vec<Frame<'module>>,
    /// Задача, чей `parallel` ждёт эту.
    parent: Option<usize>,
    /// Сколько задач её собственного `parallel` ещё идут: пока они идут, она ждёт.
    unfinished_children: usize,
    is_finished: bool,
}

impl<'module> Task<'module> {
    fn new(frame: Frame<'module>, parent: Option<usize>) -> Self {
        Task {
            frames: vec![frame],
            parent,
            unfinished_children: 0,
            is_finished: false,
        }
    }

    fn is_runnable(&self) -> bool {
        !self.is_finished && self.unfinished_children == 0
    }
}

/// Чем кончился отрезок выполнения задачи.
enum Step {
    Yield,
    Finished(Value),
    Spawn(Vec<(FunctionId, Vec<Value>)>),
}

/// Следующая задача по кругу, которая может идти. Такая есть всегда: задачи без своих
/// `parallel` не ждут никого.
fn next_runnable(tasks: &[Task<'_>], current: usize) -> usize {
    (1..=tasks.len())
        .map(|offset| (current + offset) % tasks.len())
        .find(|index| tasks[*index].is_runnable())
        .unwrap_or(current)
}

/// После этих команд задача уступает место: на настоящих ядрах здесь она ждала бы другую.
fn yields(operation: &Operation) -> bool {
    matches!(
        operation,
        Operation::PauseProcessor
            | Operation::AtomicLoad { .. }
            | Operation::AtomicStore { .. }
            | Operation::AtomicUpdate { .. }
            | Operation::AtomicCompareExchange { .. }
    )
}

/// Предел шагов и глубины вызовов, чтобы зациклившаяся программа не повесила проверку.
const STEP_LIMIT: u64 = 50_000_000;
const CALL_DEPTH_LIMIT: usize = 2_000;

pub struct Machine<'module> {
    module: &'module Module,
    /// Раскладка данных: выделение в регионе считает байты так же, как машинный код.
    layout: DataLayout,
    memory: Vec<Value>,
    /// Память устройств: байты по адресам, которые программа читала и писала через
    /// регистры (`DeviceRead`, `DeviceWrite`). Нетронутые байты — нули, как в памяти,
    /// которую тесты отдают машинному коду.
    device_memory: std::collections::HashMap<u64, u8>,
    /// Всё, что программа вывела (`Console.Print`).
    output: String,
    /// Где начнётся следующая память устройства (`RegionDma.Allocate`): адреса
    /// придуманы, байты лежат в `device_memory`.
    next_device_memory: u64,
    /// Порты ввода-вывода: последнее записанное в каждый (порт без устройства отдаёт
    /// записанное ему — так проверки видят, что программа писала).
    ports: std::collections::HashMap<u16, i128>,
    steps: u64,
    /// Сколько команд выполнила каждая функция (по имени) — если задана переменная
    /// окружения `FLICK_PROFILE`: грубый профиль, где программа тратит время. Печатается
    /// в поток ошибок, когда машина заканчивает работу.
    profile: Option<std::collections::HashMap<&'module str, u64>>,
    /// Место в тексте программы команды, которая выполняется сейчас (для сообщения об
    /// остановке).
    position: Option<intermediate_representation::SourcePosition>,
    /// Места вызовов, через которые пришли к остановке (от ближнего к первому), — их
    /// запоминает остановка.
    callers: Vec<intermediate_representation::SourcePosition>,
    /// Начало отсчёта `Clock.Nanoseconds`.
    started: std::time::Instant,
    /// Байты текстов (`text.Bytes()`): у одного текста — один массив. Текст неизменен, а его
    /// байты только читаются, поэтому копия на каждый вызов не нужна (машинный код отдаёт
    /// байты без копии); без этого поиск по тексту в цикле копировал бы его снова и снова.
    /// Ключ — адрес и длина текста; сам текст держится здесь, поэтому адрес не достанется
    /// другому тексту.
    text_bytes: std::collections::HashMap<(usize, usize), (Rc<str>, Value)>,
    /// Где лежат массивы, выделенные в регионах: ячейка хранения → (заголовок региона,
    /// конец занятого, размер элемента). `GrowArray` продлевает на месте только последнее
    /// выделение региона — как машинный код сравнивает конец массива с отметкой «занято».
    region_array_places: std::collections::HashMap<usize, (Address, i128, i128)>,
    /// Запись отладочных отметок (`flick trace`): предел отметок «дошло сюда» и сами
    /// отметки. Без `enable_trace` отметки ничего не делают — как в машинном коде.
    trace: Option<(usize, Vec<TraceEvent>)>,
    /// Сколько отметок «дошло сюда» уже записано.
    trace_hits: usize,
}

impl Drop for Machine<'_> {
    fn drop(&mut self) {
        let Some(profile) = &self.profile else {
            return;
        };
        let total: u64 = profile.values().sum::<u64>().max(1);
        // Служебные машины (значения постоянных) не печатаются.
        if total < 10_000 {
            return;
        }
        let mut rows: Vec<(&&str, &u64)> = profile.iter().collect();
        rows.sort_by(|first, second| second.1.cmp(first.1));
        eprintln!("profile: {total} instructions");
        for (name, count) in rows.into_iter().take(25) {
            eprintln!(
                "{:>6.2}%  {count:>12}  {name}",
                *count as f64 * 100.0 / total as f64
            );
        }
    }
}

impl<'module> Machine<'module> {
    pub fn new(module: &'module Module) -> Self {
        Machine {
            module,
            layout: DataLayout::new(module),
            memory: Vec::new(),
            device_memory: std::collections::HashMap::new(),
            output: String::new(),
            next_device_memory: 0x7000_0000_0000,
            ports: std::collections::HashMap::new(),
            steps: 0,
            profile: std::env::var_os("FLICK_PROFILE").map(|_| std::collections::HashMap::new()),
            position: None,
            callers: Vec::new(),
            started: std::time::Instant::now(),
            text_bytes: std::collections::HashMap::new(),
            region_array_places: std::collections::HashMap::new(),
            trace: None,
            trace_hits: 0,
        }
    }

    /// Записывать отладочные отметки (`Trace.Hit()` / `Trace.Value`): не больше `limit`
    /// отметок «дошло сюда», после — остановка `Trap::TraceLimitReached` (не ошибка).
    pub fn enable_trace(&mut self, limit: usize) {
        self.trace = Some((limit, Vec::new()));
        self.trace_hits = 0;
    }

    /// Записанные отметки по порядку; пусто, если запись не включена.
    pub fn trace_events(&self) -> &[TraceEvent] {
        self.trace.as_ref().map_or(&[], |(_, events)| events)
    }

    /// Значение видом литерала Flick для отладочной отметки: составные — по раскладке
    /// модуля, элементы массива — из памяти. Текст — в кавычках, как литерал.
    /// Показ ограничен по длине: одна отметка не должна занимать экран.
    fn trace_value_text(&self, value: &Value, value_type: &IrType) -> Result<String, Trap> {
        const SHOWN_CHARACTERS: usize = 240;
        let shown = self.trace_value_text_full(value, value_type)?;
        if shown.chars().count() > SHOWN_CHARACTERS {
            let cut: String = shown.chars().take(SHOWN_CHARACTERS).collect();
            Ok(format!("{cut}…"))
        } else {
            Ok(shown)
        }
    }

    fn trace_value_text_full(&self, value: &Value, value_type: &IrType) -> Result<String, Trap> {
        Ok(match (value, value_type) {
            (Value::Text(text), _) => format!("{text:?}"),
            (Value::Unit, _) => "()".to_string(),
            (Value::Struct(fields), IrType::Struct(struct_id)) => {
                let layout = &self.module.structs[struct_id.0];
                let parts = fields
                    .iter()
                    .zip(&layout.fields)
                    .map(|(field, (name, field_type))| {
                        Ok(format!(
                            "{name}: {}",
                            self.trace_value_text(field, field_type)?
                        ))
                    })
                    .collect::<Result<Vec<String>, Trap>>()?;
                format!(
                    "{}{{{}}}",
                    trace_display_name(&layout.name),
                    parts.join(", ")
                )
            }
            (Value::Variant { tag, payload }, IrType::Enum(enum_id)) => {
                let layout = &self.module.enums[enum_id.0];
                let variant = layout.variants.get(*tag).ok_or_else(|| {
                    Trap::MalformedProgram(format!("variant {tag} does not exist"))
                })?;
                let parts = payload
                    .iter()
                    .zip(&variant.payload)
                    .map(|(field, field_type)| self.trace_value_text(field, field_type))
                    .collect::<Result<Vec<String>, Trap>>()?;
                let name = trace_display_name(&layout.name);
                if parts.is_empty() {
                    format!("{name}.{}", variant.name)
                } else {
                    format!("{name}.{}({})", variant.name, parts.join(", "))
                }
            }
            (Value::Elements(elements), IrType::Array(element_type)) => {
                self.trace_elements_text(elements, element_type)?
            }
            (_, IrType::Array(element_type)) => {
                let elements = self.array_elements(value)?;
                self.trace_elements_text(elements, element_type)?
            }
            (Value::Function(function), _) => self
                .module
                .functions
                .get(function.0)
                .map_or_else(|| format!("{value}"), |function| function.name.clone()),
            // Указатели и всё редкое — как есть; скаляры — обычным показом значения.
            _ => show_value(value.clone(), value_type).unwrap_or_else(|_| format!("{value}")),
        })
    }

    /// Элементы массива для отметки; длинный массив сокращается, чтобы одна отметка
    /// не похоронила отчёт.
    fn trace_elements_text(
        &self,
        elements: &[Value],
        element_type: &IrType,
    ) -> Result<String, Trap> {
        const SHOWN_ELEMENTS: usize = 32;
        let parts = elements
            .iter()
            .take(SHOWN_ELEMENTS)
            .map(|element| self.trace_value_text(element, element_type))
            .collect::<Result<Vec<String>, Trap>>()?;
        let mut shown = parts.join(", ");
        if elements.len() > SHOWN_ELEMENTS {
            shown.push_str(&format!(", … ({} more)", elements.len() - SHOWN_ELEMENTS));
        }
        Ok(format!("[{shown}]"))
    }

    /// Откуда вызывалась функция, в которой случилась остановка: места вызовов
    /// (`файл:строка:столбец`), от ближнего к первому. Встроенные оптимизатором вызовы
    /// отдельного места не имеют.
    pub fn stop_callers(&self) -> Vec<String> {
        self.callers
            .iter()
            .filter_map(|position| self.module.describe_position(*position))
            .collect()
    }

    /// Где в тексте программы машина остановилась (`файл:строка:столбец`), если известно.
    pub fn stop_position(&self) -> Option<String> {
        self.module.describe_position(self.position?)
    }

    /// Всё, что программа вывела к этому моменту.
    pub fn output(&self) -> &str {
        &self.output
    }

    /// Кладёт значение в новую ячейку памяти и возвращает указатель на него.
    pub fn allocate(&mut self, value: Value) -> Value {
        self.memory.push(value);
        Value::Pointer(Address {
            cell: self.memory.len() - 1,
            path: Vec::new(),
        })
    }

    /// Ещё не записанное значение типа: у структуры — её поля (тоже не записанные), чтобы
    /// поле можно было записать до записи всей структуры (запись по полям, `store` в
    /// `field_address`).
    fn unwritten(&self, value_type: &IrType, depth: usize) -> Value {
        match value_type {
            IrType::Struct(id) if depth < 64 => match self.module.structs.get(id.0) {
                Some(layout) => Value::Struct(
                    layout
                        .fields
                        .iter()
                        .map(|(_, field_type)| self.unwritten(field_type, depth + 1))
                        .collect(),
                ),
                None => Value::Uninitialized,
            },
            _ => Value::Uninitialized,
        }
    }

    /// Создаёт массив в памяти и возвращает его ручку.
    pub fn allocate_array(&mut self, elements: Vec<Value>) -> Value {
        let count = elements.len();
        self.memory.push(Value::Elements(elements));
        Value::Array {
            storage: Address {
                cell: self.memory.len() - 1,
                path: Vec::new(),
            },
            start: 0,
            count,
        }
    }

    /// Значение по указателю или все элементы по ручке массива.
    pub fn read(&self, pointer: &Value) -> Result<Value, Trap> {
        match pointer {
            Value::Pointer(address) => self.at(address).cloned(),
            Value::Array { .. } => Ok(Value::Elements(self.array_elements(pointer)?.to_vec())),
            other => Err(Trap::MalformedProgram(format!("{other} is not an address"))),
        }
    }

    pub fn call_by_name(&mut self, name: &str, arguments: Vec<Value>) -> Result<Value, Trap> {
        let function = self
            .module
            .function_by_name(name)
            .ok_or_else(|| Trap::MalformedProgram(format!("there is no function `{name}`")))?;
        self.call(function, arguments)
    }

    pub fn call(&mut self, function_id: FunctionId, arguments: Vec<Value>) -> Result<Value, Trap> {
        let module = self.module;
        let function = module.functions.get(function_id.0).ok_or_else(|| {
            Trap::MalformedProgram(format!("function {} does not exist", function_id.0))
        })?;
        if arguments.len() != function.parameters.len() {
            return Err(Trap::MalformedProgram(format!(
                "`{}` takes {} arguments, got {}",
                function.name,
                function.parameters.len(),
                arguments.len()
            )));
        }
        // Значение `float32` извне (например, `0.1` из командной строки) округляется до
        // `float32`, как его увидел бы машинный код.
        let arguments: Vec<Value> = arguments
            .into_iter()
            .zip(&function.parameters)
            .map(|(argument, parameter)| match argument {
                Value::Float(value) => {
                    Value::Float(round_float(function.value_type(*parameter), value))
                }
                other => other,
            })
            .collect();
        self.run_tasks(function, arguments)
    }

    /// Выполняет вызов до конца. Задачи `parallel` идут по очереди на одном потоке, но не
    /// целиком: задача уступает место следующей на `Processor.Pause()` и атомарных
    /// операциях — там, где на настоящих ядрах она ждала бы другую задачу (канал, флаг).
    /// Поэтому задачи, которые общаются через атомарные ячейки, не зависают, а ответ
    /// по-прежнему один и тот же при каждом запуске.
    fn run_tasks(
        &mut self,
        function: &'module Function,
        arguments: Vec<Value>,
    ) -> Result<Value, Trap> {
        let mut tasks = vec![Task::new(Frame::new(function, arguments, None), None)];
        let mut current = 0;
        loop {
            let step = match self.advance(&mut tasks[current]) {
                Ok(step) => step,
                Err(trap) => {
                    self.callers = callers_of(&tasks[current]);
                    return Err(trap);
                }
            };
            match step {
                Step::Yield => current = next_runnable(&tasks, current),
                Step::Finished(value) => {
                    tasks[current].is_finished = true;
                    let Some(parent) = tasks[current].parent else {
                        return Ok(value);
                    };
                    tasks[parent].unfinished_children -= 1;
                    // Закончившиеся задачи в конце списка больше не нужны (родитель всегда
                    // раньше своих задач, поэтому номера остальных не меняются).
                    while tasks.len() > 1 && tasks.last().is_some_and(|task| task.is_finished) {
                        tasks.pop();
                    }
                    current = next_runnable(&tasks, current.min(tasks.len() - 1));
                }
                Step::Spawn(calls) => {
                    if calls.is_empty() {
                        continue;
                    }
                    tasks[current].unfinished_children = calls.len();
                    let first = tasks.len();
                    for (callee, arguments) in calls {
                        let callee = self.function(callee)?;
                        tasks.push(Task::new(
                            Frame::new(callee, arguments, None),
                            Some(current),
                        ));
                    }
                    current = first;
                }
            }
        }
    }

    fn function(&self, function_id: FunctionId) -> Result<&'module Function, Trap> {
        let module = self.module;
        module.functions.get(function_id.0).ok_or_else(|| {
            Trap::MalformedProgram(format!("function {} does not exist", function_id.0))
        })
    }

    /// Выполняет задачу, пока она не уступит место, не закончится или не запустит
    /// задачи `parallel`.
    fn advance(&mut self, task: &mut Task<'module>) -> Result<Step, Trap> {
        loop {
            let Some(frame) = task.frames.last_mut() else {
                return Err(Trap::MalformedProgram("a task without calls".to_string()));
            };
            let function = frame.function;
            let block = function
                .blocks
                .get(frame.block.0)
                .ok_or_else(|| Trap::MalformedProgram("no such block".to_string()))?;
            if let Some(instruction) = block.instructions.get(frame.position) {
                frame.position += 1;
                self.steps += 1;
                if instruction.position.is_some() {
                    self.position = instruction.position;
                }
                // Константы и постоянные таблицы в машинном коде ничего не стоят: профиль
                // считает только команды, у которых есть работа.
                if let Some(profile) = &mut self.profile
                    && !matches!(
                        instruction.operation,
                        Operation::Constant(_) | Operation::ConstantArray { .. }
                    )
                {
                    *profile.entry(function.name.as_str()).or_default() += 1;
                }
                if self.steps > STEP_LIMIT {
                    return Err(Trap::TooManySteps);
                }
                let direct_or_indirect = match &instruction.operation {
                    Operation::Call {
                        function,
                        arguments,
                    } => Some((*function, arguments)),
                    Operation::CallIndirect { callee, arguments } => {
                        match get(&frame.values, *callee)? {
                            Value::Function(function) => Some((function, arguments)),
                            other => {
                                return Err(Trap::MalformedProgram(format!(
                                    "{other} is not a function"
                                )));
                            }
                        }
                    }
                    _ => None,
                };
                if let Some((callee, arguments)) = direct_or_indirect {
                    let arguments = arguments
                        .iter()
                        .map(|value| get(&frame.values, *value))
                        .collect::<Result<Vec<Value>, Trap>>()?;
                    let callee = self.function(callee)?;
                    if task.frames.len() >= CALL_DEPTH_LIMIT {
                        return Err(Trap::TooDeepRecursion);
                    }
                    task.frames
                        .push(Frame::new(callee, arguments, Some(instruction.result)));
                    continue;
                }
                match &instruction.operation {
                    Operation::Parallel { calls } => {
                        let calls = calls
                            .iter()
                            .map(|call| {
                                let arguments = call
                                    .arguments
                                    .iter()
                                    .map(|value| get(&frame.values, *value))
                                    .collect::<Result<Vec<Value>, Trap>>()?;
                                Ok((call.function, arguments))
                            })
                            .collect::<Result<Vec<_>, Trap>>()?;
                        frame.values[instruction.result.0] = Some(Value::Unit);
                        return Ok(Step::Spawn(calls));
                    }
                    operation => {
                        let value =
                            self.execute(function, &frame.values, operation, instruction.result)?;
                        frame.values[instruction.result.0] = Some(value);
                        if yields(operation) {
                            return Ok(Step::Yield);
                        }
                    }
                }
                continue;
            }
            if block.position.is_some() && matches!(block.terminator, Terminator::Trap(_)) {
                self.position = block.position;
            }
            match &block.terminator {
                Terminator::Jump { target, arguments } => {
                    let arguments = arguments
                        .iter()
                        .map(|value| get(&frame.values, *value))
                        .collect::<Result<Vec<Value>, Trap>>()?;
                    frame.enter(*target, arguments)?;
                }
                Terminator::Branch {
                    condition,
                    if_true,
                    if_false,
                } => {
                    let target = match get(&frame.values, *condition)? {
                        Value::Boolean(true) => *if_true,
                        Value::Boolean(false) => *if_false,
                        other => {
                            return Err(Trap::MalformedProgram(format!(
                                "branch on {other}, not a boolean"
                            )));
                        }
                    };
                    frame.enter(target, Vec::new())?;
                }
                Terminator::Return(value) => {
                    let value = match value {
                        Some(value) => get(&frame.values, *value)?,
                        None => Value::Unit,
                    };
                    let result = frame.result;
                    task.frames.pop();
                    match (task.frames.last_mut(), result) {
                        (Some(caller), Some(result)) => caller.values[result.0] = Some(value),
                        _ => return Ok(Step::Finished(value)),
                    }
                }
                Terminator::Unreachable => {
                    return Err(Trap::UnreachableReached {
                        function: function.name.clone(),
                    });
                }
                Terminator::Trap(TrapCode::IterationLimitExceeded) => {
                    return Err(Trap::IterationLimitExceeded);
                }
                Terminator::Trap(TrapCode::BitFieldOverflow) => {
                    return Err(Trap::BitFieldOverflow);
                }
                Terminator::Trap(TrapCode::ExpectationFailed) => {
                    return Err(Trap::ExpectationFailed);
                }
                Terminator::Trap(TrapCode::PointOutsideTexture) => {
                    return Err(Trap::PointOutsideTexture);
                }
                Terminator::Trap(TrapCode::RegionFull) => {
                    return Err(Trap::RegionFull);
                }
                Terminator::Trap(TrapCode::SplitLengthsDiffer) => {
                    return Err(Trap::SplitLengthsDiffer);
                }
                Terminator::Trap(TrapCode::DeviceAccessOutOfBounds) => {
                    return Err(Trap::DeviceAccessOutOfBounds);
                }
            }
        }
    }

    // ----- Память -----

    fn at(&self, address: &Address) -> Result<&Value, Trap> {
        let mut current = self
            .memory
            .get(address.cell)
            .ok_or_else(|| Trap::MalformedProgram("address outside memory".to_string()))?;
        for &step in &address.path {
            current = match current {
                Value::Struct(fields) => fields.get(step),
                Value::Elements(elements) => elements.get(step),
                _ => None,
            }
            .ok_or_else(|| Trap::MalformedProgram("address path does not exist".to_string()))?;
        }
        Ok(current)
    }

    fn at_mut(&mut self, address: &Address) -> Result<&mut Value, Trap> {
        let mut current = self
            .memory
            .get_mut(address.cell)
            .ok_or_else(|| Trap::MalformedProgram("address outside memory".to_string()))?;
        for &step in &address.path {
            current = match current {
                Value::Struct(fields) => fields.get_mut(step),
                Value::Elements(elements) => elements.get_mut(step),
                _ => None,
            }
            .ok_or_else(|| Trap::MalformedProgram("address path does not exist".to_string()))?;
        }
        Ok(current)
    }

    // ----- Команды -----

    fn execute(
        &mut self,
        function: &Function,
        values: &[Option<Value>],
        operation: &Operation,
        result: ValueId,
    ) -> Result<Value, Trap> {
        let result_type = function.value_type(result);
        match operation {
            Operation::Constant(constant) => Ok(match constant {
                Constant::Unit => Value::Unit,
                Constant::Boolean(value) => Value::Boolean(*value),
                Constant::Integer(value) => Value::Integer(*value),
                Constant::Float(value) => Value::Float(round_float(result_type, *value)),
                Constant::Text(value) => Value::Text(Rc::from(value.as_str())),
            }),
            Operation::RegionMark { region } => {
                let (_, used, _) = self.region_counters(&get(values, *region)?)?;
                Ok(Value::Integer(used))
            }
            Operation::RegionRewind { region, mark } => {
                let (address, _, capacity) = self.region_counters(&get(values, *region)?)?;
                let Value::Integer(mark) = get(values, *mark)? else {
                    return Err(Trap::MalformedProgram(
                        "the mark is not a number".to_string(),
                    ));
                };
                *self.at_mut(&address)? =
                    Value::Struct(vec![Value::Integer(mark), Value::Integer(capacity)]);
                Ok(Value::Unit)
            }
            Operation::ReadBytes {
                array,
                index,
                width,
                big_endian,
            } => {
                let handle = get(values, *array)?;
                let start = self.byte_run_start(&handle, get(values, *index)?, *width)?;
                let elements = self.array_elements(&handle)?;
                let mut number: i128 = 0;
                for place in 0..usize::from(*width) {
                    let at = if *big_endian {
                        place
                    } else {
                        usize::from(*width) - 1 - place
                    };
                    let Value::Integer(byte) = &elements[start + at] else {
                        return Err(Trap::UninitializedRead);
                    };
                    number = number << 8 | byte;
                }
                Ok(Value::Integer(number))
            }
            Operation::WriteBytes {
                array,
                index,
                value,
                width,
                big_endian,
            } => {
                let handle = get(values, *array)?;
                let start = self.byte_run_start(&handle, get(values, *index)?, *width)?;
                let Value::Integer(number) = get(values, *value)? else {
                    return Err(Trap::MalformedProgram("bytes of a non-number".to_string()));
                };
                let Value::Array {
                    storage,
                    start: first,
                    ..
                } = handle
                else {
                    return Err(Trap::MalformedProgram("not an array".to_string()));
                };
                for place in 0..usize::from(*width) {
                    let shift = if *big_endian {
                        8 * (usize::from(*width) - 1 - place)
                    } else {
                        8 * place
                    };
                    let address = storage.child(first + start + place);
                    *self.at_mut(&address)? = Value::Integer(number >> shift & 0xFF);
                }
                Ok(Value::Unit)
            }
            Operation::Select {
                condition,
                if_true,
                if_false,
            } => match get(values, *condition)? {
                Value::Boolean(true) => Ok(get(values, *if_true)?.clone()),
                Value::Boolean(false) => Ok(get(values, *if_false)?.clone()),
                other => Err(Trap::MalformedProgram(format!(
                    "select on {other}, not a boolean"
                ))),
            },
            Operation::Unary { operator, operand } => {
                let operand_value = get(values, *operand)?;
                unary(*operator, operand_value, result_type)
            }
            Operation::Binary {
                operator,
                mode,
                left,
                right,
            } => {
                let operand_type = function.value_type(*left);
                let left_value = get(values, *left)?;
                let right_value = get(values, *right)?;
                self.binary(*operator, *mode, left_value, right_value, operand_type)
            }
            Operation::Compare {
                comparison,
                left,
                right,
            } => {
                let left_value = get(values, *left)?;
                let right_value = get(values, *right)?;
                compare(*comparison, &left_value, &right_value)
            }
            Operation::Convert { value, mode } => {
                let source_type = function.value_type(*value);
                let source = get(values, *value)?;
                self.convert(source, source_type, result_type, *mode)
            }
            Operation::MakeStruct { fields, .. } => Ok(Value::Struct(
                fields
                    .iter()
                    .map(|field| get(values, *field))
                    .collect::<Result<Vec<Value>, Trap>>()?,
            )),
            Operation::ExtractField { value, field } => match get(values, *value)? {
                Value::Struct(mut fields) if *field < fields.len() => {
                    Ok(fields.swap_remove(*field))
                }
                other => Err(Trap::MalformedProgram(format!(
                    "no field {field} in {other}"
                ))),
            },
            Operation::MakeVariant {
                variant, payload, ..
            } => Ok(Value::Variant {
                tag: *variant,
                payload: payload
                    .iter()
                    .map(|value| get(values, *value))
                    .collect::<Result<Vec<Value>, Trap>>()?,
            }),
            Operation::VariantTag { value } => match get(values, *value)? {
                Value::Variant { tag, .. } => Ok(Value::Integer(tag as i128)),
                other => Err(Trap::MalformedProgram(format!("{other} is not a variant"))),
            },
            Operation::ExtractVariantField {
                value,
                variant,
                field,
            } => match get(values, *value)? {
                Value::Variant { tag, mut payload }
                    if tag == *variant && *field < payload.len() =>
                {
                    Ok(payload.swap_remove(*field))
                }
                other => Err(Trap::MalformedProgram(format!(
                    "{other} is not variant {variant} with field {field}"
                ))),
            },
            Operation::StackSlot { slot_type } => {
                let shaped = self.unwritten(slot_type, 0);
                Ok(self.allocate(shaped))
            }
            Operation::Load { pointer } => match get(values, *pointer)? {
                Value::Pointer(address) => {
                    let value = self.at(&address)?.clone();
                    if value == Value::Uninitialized {
                        return Err(Trap::UninitializedRead);
                    }
                    Ok(value)
                }
                other => Err(Trap::MalformedProgram(format!("load from {other}"))),
            },
            Operation::Store { pointer, value } => {
                let new_value = get(values, *value)?;
                match get(values, *pointer)? {
                    Value::Pointer(address) => {
                        *self.at_mut(&address)? = new_value;
                        Ok(Value::Unit)
                    }
                    other => Err(Trap::MalformedProgram(format!("store to {other}"))),
                }
            }
            Operation::FieldAddress { pointer, field } => match get(values, *pointer)? {
                Value::Pointer(address) => Ok(Value::Pointer(address.child(*field))),
                other => Err(Trap::MalformedProgram(format!("field address of {other}"))),
            },
            Operation::ArrayCount { array } => {
                let elements = self.array_elements(&get(values, *array)?)?;
                Ok(Value::Integer(elements.len() as i128))
            }
            Operation::ArraySlice { array, start, end } => {
                let handle = get(values, *array)?;
                let (Value::Integer(first), Value::Integer(last)) =
                    (get(values, *start)?, get(values, *end)?)
                else {
                    return Err(Trap::MalformedProgram(
                        "slice bounds are not integers".to_string(),
                    ));
                };
                let Value::Array {
                    storage,
                    start: offset,
                    count,
                } = handle
                else {
                    return Err(Trap::MalformedProgram("not an array".to_string()));
                };
                if first < 0 || first > last || last > count as i128 {
                    return Err(Trap::SliceOutOfBounds {
                        start: first,
                        end: last,
                        count,
                    });
                }
                Ok(Value::Array {
                    storage,
                    start: offset + first as usize,
                    count: (last - first) as usize,
                })
            }
            // Задачи `parallel` интерпретатор выполняет по очереди, поэтому атомарные
            // операции — обычные чтения и записи ячейки.
            Operation::AtomicLoad { pointer, .. } => self.read(&get(values, *pointer)?),
            Operation::AtomicStore { pointer, value, .. } => {
                let Value::Pointer(address) = get(values, *pointer)? else {
                    return Err(Trap::MalformedProgram("not an atomic cell".to_string()));
                };
                *self.at_mut(&address)? = get(values, *value)?;
                Ok(Value::Unit)
            }
            Operation::AtomicUpdate {
                pointer,
                operation,
                value,
                ..
            } => {
                let Value::Pointer(address) = get(values, *pointer)? else {
                    return Err(Trap::MalformedProgram("not an atomic cell".to_string()));
                };
                let previous = self.at(&address)?.clone();
                let operand = get(values, *value)?;
                let updated = match (operation, &previous, &operand) {
                    (intermediate_representation::AtomicOperation::Exchange, _, _) => operand,
                    (operation, Value::Integer(old), Value::Integer(change)) => {
                        let IrType::Integer(integer) = function.value_type(*value) else {
                            return Err(Trap::MalformedProgram(
                                "atomic arithmetic on a non-integer".to_string(),
                            ));
                        };
                        let exact = match operation {
                            intermediate_representation::AtomicOperation::WrappingAdd => {
                                old + change
                            }
                            intermediate_representation::AtomicOperation::Minimum => {
                                *old.min(change)
                            }
                            intermediate_representation::AtomicOperation::Maximum => {
                                *old.max(change)
                            }
                            _ => old - change,
                        };
                        Value::Integer(integer.wrap(exact))
                    }
                    _ => {
                        return Err(Trap::MalformedProgram(
                            "atomic arithmetic on a non-integer".to_string(),
                        ));
                    }
                };
                *self.at_mut(&address)? = updated;
                Ok(previous)
            }
            Operation::AtomicCompareExchange {
                pointer,
                expected,
                desired,
            } => {
                let Value::Pointer(address) = get(values, *pointer)? else {
                    return Err(Trap::MalformedProgram("not an atomic cell".to_string()));
                };
                let previous = self.at(&address)?.clone();
                if previous == get(values, *expected)? {
                    *self.at_mut(&address)? = get(values, *desired)?;
                }
                Ok(previous)
            }
            Operation::ConstantArray { elements } => {
                let elements = elements
                    .iter()
                    .map(|value| get(values, *value))
                    .collect::<Result<Vec<Value>, Trap>>()?;
                Ok(self.allocate_array(elements))
            }
            Operation::RegionCopyArray {
                region,
                array,
                result,
            } => {
                let region = get(values, *region)?;
                let IrType::Array(element_type) = function.value_type(*array).clone() else {
                    return Err(Trap::MalformedProgram("not an array".to_string()));
                };
                let elements = self.array_elements(&get(values, *array)?)?.to_vec();
                self.allocate_in_region(&region, elements, &element_type, *result)
            }
            Operation::RegionGrowArray {
                region,
                array,
                count,
                initial,
                result,
            } => {
                let region = get(values, *region)?;
                let Value::Integer(count) = get(values, *count)? else {
                    return Err(Trap::MalformedProgram(
                        "the count is not a number".to_string(),
                    ));
                };
                let Value::Array {
                    storage,
                    start,
                    count: old_count,
                } = get(values, *array)?
                else {
                    return Err(Trap::MalformedProgram("not an array".to_string()));
                };
                let element_type = function.value_type(*initial).clone();
                let initial = get(values, *initial)?;
                let (address, used, capacity) = self.region_counters(&region)?;
                let element = self.layout.layout_of(&element_type);
                let size = i128::from(element.size);
                let Some((place_region, place_end, place_size)) =
                    self.region_array_places.get(&storage.cell).cloned()
                else {
                    return self.region_full(*result);
                };
                // Только целый массив (не срез), последнее выделение региона, рост вперёд.
                let old_count = old_count as i128;
                if start != 0
                    || place_region != address
                    || place_end != used
                    || place_size != size
                    || count <= old_count
                {
                    return self.region_full(*result);
                }
                let offset = place_end - old_count * size;
                let Some(new_end) = count
                    .checked_mul(size)
                    .and_then(|bytes| bytes.checked_add(offset))
                else {
                    return self.region_full(*result);
                };
                if new_end > capacity {
                    return self.region_full(*result);
                }
                *self.at_mut(&address)? =
                    Value::Struct(vec![Value::Integer(new_end), Value::Integer(capacity)]);
                let added = usize::try_from(count - old_count).unwrap_or(0);
                if let Some(Value::Elements(elements)) = self.memory.get_mut(storage.cell) {
                    elements.extend(vec![initial; added]);
                }
                self.region_array_places
                    .insert(storage.cell, (address, new_end, size));
                Ok(Value::Variant {
                    tag: self.variant_index(*result, "Ok")?,
                    payload: vec![Value::Array {
                        storage,
                        start: 0,
                        count: count as usize,
                    }],
                })
            }
            // Доказанное обращение интерпретатор всё равно проверяет: ошибка доказательства
            // была бы видна как остановка здесь и расхождение с машинным кодом.
            Operation::ArrayElementAddress { array, index }
            | Operation::ArrayElementAddressInside { array, index } => {
                let handle = get(values, *array)?;
                let Value::Integer(position) = get(values, *index)? else {
                    return Err(Trap::MalformedProgram(
                        "array index is not an integer".to_string(),
                    ));
                };
                let count = self.array_elements(&handle)?.len();
                if position < 0 || position >= count as i128 {
                    return Err(Trap::IndexOutOfBounds {
                        index: position,
                        count,
                    });
                }
                let Value::Array { storage, start, .. } = handle else {
                    return Err(Trap::MalformedProgram("not an array".to_string()));
                };
                Ok(Value::Pointer(storage.child(start + position as usize)))
            }
            Operation::RegionCreate { capacity, .. } => {
                let Value::Integer(capacity) = get(values, *capacity)? else {
                    return Err(Trap::MalformedProgram(
                        "the capacity is not a number".to_string(),
                    ));
                };
                Ok(self.allocate(Value::Struct(vec![
                    Value::Integer(0),
                    Value::Integer(capacity),
                ])))
            }
            Operation::RegionRelease { region } => {
                let (address, _, capacity) = self.region_counters(&get(values, *region)?)?;
                *self.at_mut(&address)? =
                    Value::Struct(vec![Value::Integer(-1), Value::Integer(capacity)]);
                Ok(Value::Unit)
            }
            Operation::DmaAllocate { byte_count, result } => {
                let Value::Integer(byte_count) = get(values, *byte_count)? else {
                    return Err(Trap::MalformedProgram(
                        "the byte count is not a number".to_string(),
                    ));
                };
                // Новые адреса: байты памяти устройства, которых ещё не касались, — нули.
                let address = self.next_device_memory;
                let pages = (byte_count as u64).div_ceil(4096).max(1);
                self.next_device_memory += pages * 4096;
                Ok(Value::Variant {
                    tag: self.variant_index(*result, "Ok")?,
                    payload: vec![Value::Integer(i128::from(address))],
                })
            }
            Operation::DmaRelease { .. } => Ok(Value::Unit),
            Operation::FileRead {
                region,
                path,
                contents,
                result,
            } => {
                let path = text_value(&get(values, *path)?)?;
                let as_text = *contents != intermediate_representation::FileContents::Bytes;
                let read = if *contents == intermediate_representation::FileContents::Folder {
                    intermediate_representation::folder_listing(path.as_ref())
                        .map(String::into_bytes)
                } else {
                    std::fs::read(path.as_ref())
                };
                let bytes = match read {
                    Ok(bytes) => bytes,
                    Err(error) => return self.error_variant(*result, file_error_name(&error)),
                };
                let region = get(values, *region)?;
                if as_text {
                    match String::from_utf8(bytes) {
                        Ok(text) => self.text_in_region(&region, text, *result),
                        Err(_) => self.error_variant(*result, "InvalidUtf8"),
                    }
                } else {
                    let elements = bytes
                        .into_iter()
                        .map(|byte| Value::Integer(i128::from(byte)))
                        .collect();
                    self.allocate_in_region(
                        &region,
                        elements,
                        &IrType::Integer(intermediate_representation::IntegerType::UINT8),
                        *result,
                    )
                }
            }
            Operation::FileWrite { path, data, result } => {
                let path = text_value(&get(values, *path)?)?;
                let bytes = match get(values, *data)? {
                    Value::Text(text) => text.as_bytes().to_vec(),
                    array => self
                        .array_elements(&array)?
                        .iter()
                        .map(|byte| match byte {
                            Value::Integer(byte) => Ok(*byte as u8),
                            other => Err(Trap::MalformedProgram(format!("{other} is not a byte"))),
                        })
                        .collect::<Result<Vec<u8>, Trap>>()?,
                };
                match std::fs::write(path.as_ref(), bytes) {
                    Ok(()) => Ok(Value::Variant {
                        tag: self.variant_index(*result, "Ok")?,
                        payload: Vec::new(),
                    }),
                    Err(error) => self.error_variant(*result, file_error_name(&error)),
                }
            }
            Operation::FileExists { path, folder } => {
                let path = text_value(&get(values, *path)?)?;
                let path = std::path::Path::new(path.as_ref());
                Ok(Value::Boolean(if *folder {
                    path.is_dir()
                } else {
                    path.is_file()
                }))
            }
            Operation::FileChange {
                change,
                path,
                other,
                result,
            } => {
                let path = text_value(&get(values, *path)?)?;
                let other = match other {
                    Some(other) => text_value(&get(values, *other)?)?,
                    None => path.clone(),
                };
                match change.apply(path.as_ref(), other.as_ref()) {
                    Ok(()) => Ok(Value::Variant {
                        tag: self.variant_index(*result, "Ok")?,
                        payload: Vec::new(),
                    }),
                    Err(error) => self.error_variant(*result, file_error_name(&error)),
                }
            }
            // Время настоящее: файлы и часы — это ввод-вывод, его интерпретатор не подделывает.
            Operation::ClockRead { reading } => Ok(Value::Integer(match reading {
                ClockReading::Monotonic => self.started.elapsed().as_nanos() as i128,
                other => i128::from(other.read()),
            })),
            Operation::Screen {
                request,
                arguments,
                result,
            } => self.screen(*request, arguments, *result, values),
            Operation::Audio {
                request,
                arguments,
                result,
            } => self.audio(*request, arguments, *result, values),
            Operation::Network { request, arguments } => self.network(*request, arguments, values),
            // Интерпретатор — эталон на процессоре: ядро всегда выполняется циклами.
            Operation::GpuRun { .. }
            | Operation::GpuDraw { .. }
            | Operation::GpuHostAccess { .. } => Ok(Value::Boolean(false)),
            Operation::ClockSleep { microseconds } => {
                let Value::Integer(microseconds) = get(values, *microseconds)? else {
                    return Err(Trap::MalformedProgram(
                        "the time is not a number".to_string(),
                    ));
                };
                std::thread::sleep(std::time::Duration::from_micros(microseconds as u64));
                Ok(Value::Unit)
            }
            Operation::PortRead { port } => {
                let Value::Integer(port) = get(values, *port)? else {
                    return Err(Trap::MalformedProgram(
                        "the port is not a number".to_string(),
                    ));
                };
                let IrType::Integer(integer) = result_type else {
                    return Err(Trap::MalformedProgram(
                        "a port gives an integer".to_string(),
                    ));
                };
                let mask = (1i128 << integer.bits) - 1;
                let stored = self.ports.get(&(port as u16)).copied().unwrap_or(0);
                Ok(Value::Integer(stored & mask))
            }
            Operation::PortWrite { port, value } => {
                let (Value::Integer(port), Value::Integer(value)) =
                    (get(values, *port)?, get(values, *value)?)
                else {
                    return Err(Trap::MalformedProgram("a port takes numbers".to_string()));
                };
                self.ports.insert(port as u16, value);
                Ok(Value::Unit)
            }
            Operation::RegionPartition {
                region,
                capacity,
                result,
            } => {
                let Value::Integer(capacity) = get(values, *capacity)? else {
                    return Err(Trap::MalformedProgram(
                        "the capacity is not a number".to_string(),
                    ));
                };
                let (address, used, parent_capacity) =
                    self.region_counters(&get(values, *region)?)?;
                // Как в машинном коде: заголовок (24 байта) с выравниванием 8, память
                // раздела — с выравниванием 64.
                let header = (used + 7) / 8 * 8;
                let start = (header + 24 + 63) / 64 * 64;
                let end = start + capacity;
                if end > parent_capacity {
                    return self.region_full(*result);
                }
                *self.at_mut(&address)? =
                    Value::Struct(vec![Value::Integer(end), Value::Integer(parent_capacity)]);
                let partition = self.allocate(Value::Struct(vec![
                    Value::Integer(0),
                    Value::Integer(capacity),
                ]));
                Ok(Value::Variant {
                    tag: self.variant_index(*result, "Ok")?,
                    payload: vec![partition],
                })
            }
            Operation::RegionAllocateArray {
                region,
                count,
                initial,
                result,
            } => {
                let region = get(values, *region)?;
                let Value::Integer(count) = get(values, *count)? else {
                    return Err(Trap::MalformedProgram(
                        "the count is not a number".to_string(),
                    ));
                };
                let element_type = function.value_type(*initial).clone();
                let initial = get(values, *initial)?;
                let elements = vec![initial; usize::try_from(count).unwrap_or(0)];
                self.allocate_in_region(&region, elements, &element_type, *result)
            }
            Operation::FunctionAddress { function } | Operation::InterruptEntry { function } => {
                Ok(Value::Function(*function))
            }
            // Настоящего входа у интерпретатора нет: адрес — условный, но у каждого
            // обработчика свой и постоянный.
            Operation::InterruptEntryAddress { entry } => match get(values, *entry)? {
                Value::Function(function) => Ok(Value::Integer(
                    INTERPRETER_INTERRUPT_ENTRIES + 16 * function.0 as i128,
                )),
                _ => Err(Trap::MalformedProgram(
                    "an interrupt entry address of a non-function".to_string(),
                )),
            },
            Operation::PointerCast { pointer } => get(values, *pointer),
            // Вызовы и `parallel` выполняет `advance`: у них свой стек.
            Operation::Call { .. }
            | Operation::CallIndirect { .. }
            | Operation::Parallel { .. } => Err(Trap::MalformedProgram(
                "calls are run by the task loop".to_string(),
            )),
            // Общая память группы есть только у видеокарты: на процессоре ядро с обменом
            // выполняет своя функция группы (`Gpu.Run`).
            Operation::GroupTile { .. } | Operation::GroupShare { .. } => Err(
                Trap::MalformedProgram("group memory exists only on the GPU".to_string()),
            ),
            Operation::Assembly { .. } => Err(Trap::AssemblyNeedsMachineCode),
            // У интерпретатора нет настоящих тактов: счётчик — число выполненных шагов.
            // Он, как и настоящий, только растёт.
            Operation::ReadTimestampCounter => Ok(Value::Integer(i128::from(self.steps))),
            // Интерпретатор исполняет обращения по порядку: барьер ничего не меняет.
            Operation::PauseProcessor | Operation::MemoryBarrier | Operation::KeepValue { .. } => {
                Ok(Value::Unit)
            }
            // Один шаг интерпретатора считается микросекундой.
            Operation::TimestampCounterFrequency => Ok(Value::Integer(1_000_000)),
            Operation::ProcessorFeatures => Ok(Value::Integer(i128::from(
                intermediate_representation::processor_features::of_this_processor(),
            ))),
            Operation::DeviceRead { address, offset } => {
                let address = device_address(&get(values, *address)?, *offset)?;
                let IrType::Integer(integer) = result_type else {
                    return Err(Trap::MalformedProgram(
                        "a register is an integer".to_string(),
                    ));
                };
                let mut value: u64 = 0;
                for byte in 0..u64::from(integer.bits / 8) {
                    let stored = self
                        .device_memory
                        .get(&address.wrapping_add(byte))
                        .copied()
                        .unwrap_or(0);
                    value |= u64::from(stored) << (8 * byte);
                }
                Ok(Value::Integer(i128::from(value)))
            }
            Operation::DeviceWrite {
                address,
                offset,
                value: written,
            } => {
                let address = device_address(&get(values, *address)?, *offset)?;
                let IrType::Integer(integer) = function.value_type(*written) else {
                    return Err(Trap::MalformedProgram(
                        "a register is an integer".to_string(),
                    ));
                };
                let Value::Integer(written) = get(values, *written)? else {
                    return Err(Trap::MalformedProgram(
                        "a register is an integer".to_string(),
                    ));
                };
                for byte in 0..u64::from(integer.bits / 8) {
                    // Байты числа по порядку x86-64: младший — по меньшему адресу.
                    let part = ((written as u64) >> (8 * byte)) as u8;
                    self.device_memory.insert(address.wrapping_add(byte), part);
                }
                Ok(Value::Unit)
            }
            Operation::TextByteCount { text } => match get(values, *text)? {
                Value::Text(text) => Ok(Value::Integer(text.len() as i128)),
                other => Err(Trap::MalformedProgram(format!("{other} is not a text"))),
            },
            Operation::TextHash { text } => match get(values, *text)? {
                Value::Text(text) => Ok(Value::Integer(i128::from(text_format::text_hash(
                    text.as_bytes(),
                )))),
                other => Err(Trap::MalformedProgram(format!("{other} is not a text"))),
            },
            // Байты текста — новый массив: менять его не даёт проверка памяти, поэтому
            // копия неотличима от тех же байтов.
            Operation::TextPart { text, start, end } => {
                let (Value::Text(text), Value::Integer(first), Value::Integer(last)) = (
                    get(values, *text)?,
                    get(values, *start)?,
                    get(values, *end)?,
                ) else {
                    return Err(Trap::MalformedProgram(
                        "a text part of non-text".to_string(),
                    ));
                };
                if first < 0 || first > last || last > text.len() as i128 {
                    return Err(Trap::SliceOutOfBounds {
                        start: first,
                        end: last,
                        count: text.len(),
                    });
                }
                for position in [first, last] {
                    if !text.is_char_boundary(position as usize) {
                        return Err(Trap::TextSplitsCharacter { position });
                    }
                }
                Ok(Value::Text(Rc::from(&text[first as usize..last as usize])))
            }
            Operation::TextBytes { text } => match get(values, *text)? {
                Value::Text(text) => {
                    let key = (text.as_ptr() as usize, text.len());
                    if let Some((_, bytes)) = self.text_bytes.get(&key) {
                        return Ok(bytes.clone());
                    }
                    let bytes = self.allocate_array(
                        text.bytes()
                            .map(|byte| Value::Integer(i128::from(byte)))
                            .collect(),
                    );
                    self.text_bytes.insert(key, (text, bytes.clone()));
                    Ok(bytes)
                }
                other => Err(Trap::MalformedProgram(format!("{other} is not a text"))),
            },
            Operation::TextFromBytes {
                region,
                bytes,
                result,
            } => {
                let bytes = self
                    .array_elements(&get(values, *bytes)?)?
                    .iter()
                    .map(|byte| match byte {
                        Value::Integer(byte) => u8::try_from(*byte)
                            .map_err(|_| Trap::MalformedProgram(format!("{byte} is not a byte"))),
                        other => Err(Trap::MalformedProgram(format!("{other} is not a byte"))),
                    })
                    .collect::<Result<Vec<u8>, Trap>>()?;
                match String::from_utf8(bytes) {
                    Ok(text) => self.text_in_region(&get(values, *region)?, text, *result),
                    Err(_) => self.error_variant(*result, "InvalidUtf8"),
                }
            }
            Operation::TextConcatenate {
                region,
                first,
                second,
                result,
            } => {
                let (Value::Text(first), Value::Text(second)) =
                    (get(values, *first)?, get(values, *second)?)
                else {
                    return Err(Trap::MalformedProgram(
                        "concatenating non-texts".to_string(),
                    ));
                };
                let joined = format!("{first}{second}");
                self.text_in_region(&get(values, *region)?, joined, *result)
            }
            // Временная память текстов в интерпретаторе не нужна: текст — обычное значение.
            Operation::TextTemporaryMark => Ok(Value::Integer(0)),
            Operation::TextTemporaryRelease { .. } => Ok(Value::Unit),
            Operation::TextTemporary {
                values: parts,
                fraction_digits,
            } => {
                let mut shown = String::new();
                for (part, digits) in parts.iter().zip(fraction_digits) {
                    let part_type = function.value_type(*part).clone();
                    shown.push_str(&show_value_with(get(values, *part)?, &part_type, *digits)?);
                }
                Ok(Value::Text(shown.into()))
            }
            Operation::TextFormat {
                region,
                values: parts,
                fraction_digits,
                result,
            } => {
                let mut shown = String::new();
                for (part, digits) in parts.iter().zip(fraction_digits) {
                    let part_type = function.value_type(*part).clone();
                    shown.push_str(&show_value_with(get(values, *part)?, &part_type, *digits)?);
                }
                self.text_in_region(&get(values, *region)?, shown, *result)
            }
            Operation::TextParse { text, result } => {
                let Value::Text(text) = get(values, *text)? else {
                    return Err(Trap::MalformedProgram("parsing a non-text".to_string()));
                };
                let some = self.variant_index(*result, "Some")?;
                let number_type = self.module.enums[result.0].variants[some].payload[0].clone();
                match text_format::parse_number(&text, &number_type) {
                    Some(Number::Integer(value)) => self.some(*result, Value::Integer(value)),
                    Some(Number::Float(value)) => self.some(*result, Value::Float(value)),
                    None => self.none(*result),
                }
            }
            Operation::Print {
                value,
                fraction_digits,
                newline,
            } => {
                if let Some(value) = value
                    && let IrType::Array(_) = function.value_type(*value)
                {
                    // `Console.PrintUtf8(bytes)`.
                    let bytes = self
                        .array_elements(&get(values, *value)?)?
                        .iter()
                        .map(|byte| match byte {
                            Value::Integer(byte) => u8::try_from(*byte).unwrap_or(0),
                            _ => 0,
                        })
                        .collect::<Vec<u8>>();
                    self.output.push_str(&String::from_utf8_lossy(&bytes));
                } else if let Some(value) = value {
                    let value_type = function.value_type(*value).clone();
                    let shown =
                        show_value_with(get(values, *value)?, &value_type, *fraction_digits)?;
                    self.output.push_str(&shown);
                }
                if *newline {
                    self.output.push('\n');
                }
                Ok(Value::Unit)
            }
            Operation::Trace { label, value } => {
                // Без включённой записи отметка ничего не делает — как в машинном коде.
                if self.trace.is_some() {
                    let Value::Text(label_text) = get(values, *label)? else {
                        return Err(Trap::MalformedProgram(
                            "a trace label is not a text".to_string(),
                        ));
                    };
                    let shown = match value {
                        Some(value) => {
                            let value_type = function.value_type(*value).clone();
                            Some(self.trace_value_text(&get(values, *value)?, &value_type)?)
                        }
                        None => None,
                    };
                    let place = self
                        .position
                        .and_then(|position| self.module.describe_position(position));
                    if shown.is_none() {
                        let limit = self.trace.as_ref().map_or(0, |(limit, _)| *limit);
                        if self.trace_hits >= limit {
                            return Err(Trap::TraceLimitReached);
                        }
                        self.trace_hits += 1;
                    }
                    if let Some((_, events)) = &mut self.trace {
                        events.push(TraceEvent {
                            place,
                            label: label_text.to_string(),
                            value: shown,
                        });
                    }
                }
                Ok(Value::Unit)
            }
            // Задачи не мешают друг другу, поэтому по очереди — тот же результат.
            Operation::Math {
                function: math,
                arguments,
            } => {
                let operand_type = arguments
                    .first()
                    .map_or(IrType::Unit, |first| function.value_type(*first).clone());
                let arguments = arguments
                    .iter()
                    .map(|value| get(values, *value))
                    .collect::<Result<Vec<Value>, Trap>>()?;
                math_function(*math, &arguments, &operand_type)
            }
            Operation::MakeVector { lanes } => Ok(Value::Vector(
                lanes
                    .iter()
                    .map(|lane| match get(values, *lane)? {
                        Value::Float(value) => Ok(value),
                        other => Err(Trap::MalformedProgram(format!("{other} is not a float"))),
                    })
                    .collect::<Result<_, _>>()?,
            )),
            Operation::VectorLane { vector, lane } => match get(values, *vector)? {
                Value::Vector(lanes) => {
                    lanes.get(*lane).copied().map(Value::Float).ok_or_else(|| {
                        Trap::MalformedProgram(format!("a vector has no number {lane}"))
                    })
                }
                other => Err(Trap::MalformedProgram(format!("{other} is not a vector"))),
            },
            Operation::ReplaceVectorLane {
                vector,
                lane,
                value,
            } => match (get(values, *vector)?, get(values, *value)?) {
                (Value::Vector(mut lanes), Value::Float(value)) if *lane < lanes.len() => {
                    lanes[*lane] = value;
                    Ok(Value::Vector(lanes))
                }
                (vector, value) => Err(Trap::MalformedProgram(format!(
                    "cannot put {value} into {vector} at {lane}"
                ))),
            },
        }
    }

    /// Номер первого байта `width` байтов подряд; все должны быть в массиве.
    fn byte_run_start(&self, handle: &Value, index: Value, width: u8) -> Result<usize, Trap> {
        let Value::Integer(position) = index else {
            return Err(Trap::MalformedProgram(
                "byte index is not an integer".to_string(),
            ));
        };
        let count = self.array_elements(handle)?.len();
        if position < 0 || position + i128::from(width) > count as i128 {
            return Err(Trap::IndexOutOfBounds {
                index: position + i128::from(width) - 1,
                count,
            });
        }
        Ok(position as usize)
    }

    fn array_elements(&self, handle: &Value) -> Result<&[Value], Trap> {
        let Value::Array {
            storage,
            start,
            count,
        } = handle
        else {
            return Err(Trap::MalformedProgram(format!("{handle} is not an array")));
        };
        match self.at(storage)? {
            Value::Elements(elements) => elements
                .get(*start..start + count)
                .ok_or_else(|| Trap::MalformedProgram("a slice outside its storage".to_string())),
            other => Err(Trap::MalformedProgram(format!(
                "{other} is not array storage"
            ))),
        }
    }

    fn binary(
        &self,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: Value,
        right: Value,
        operand_type: &IrType,
    ) -> Result<Value, Trap> {
        match (left, right, operand_type) {
            (Value::Integer(left), Value::Integer(right), IrType::Integer(integer)) => {
                self.integer_binary(operator, mode, left, right, *integer)
            }
            (Value::Vector(left), Value::Vector(right), _) => left
                .iter()
                .zip(&right)
                .map(|(left, right)| {
                    arithmetic::float_binary(operator, *left, *right, &IrType::Float32)
                })
                .collect::<Option<Vec<f64>>>()
                .map(Value::Vector)
                .ok_or_else(|| Trap::MalformedProgram("this operation on vectors".to_string())),
            (Value::Float(left), Value::Float(right), _) => {
                arithmetic::float_binary(operator, left, right, operand_type)
                    .map(Value::Float)
                    .ok_or_else(|| {
                        Trap::MalformedProgram("bitwise operation on floats".to_string())
                    })
            }
            (left, right, _) => Err(Trap::MalformedProgram(format!(
                "arithmetic on {left} and {right}"
            ))),
        }
    }

    fn integer_binary(
        &self,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: i128,
        right: i128,
        integer: IntegerType,
    ) -> Result<Value, Trap> {
        let result =
            arithmetic::integer_binary(operator, mode, left, right, integer).map_err(trap_from)?;
        match (mode, result) {
            (ArithmeticMode::Optional(layout), Some(value)) => {
                self.some(layout, Value::Integer(value))
            }
            (ArithmeticMode::Optional(layout), None) => self.none(layout),
            (_, Some(value)) => Ok(Value::Integer(value)),
            (_, None) => Err(Trap::MalformedProgram(
                "an operation without a result".to_string(),
            )),
        }
    }

    // ----- Option -----

    // ----- Регионы -----

    /// Регион в памяти машины: ячейка со счётчиком занятых байт и ёмкостью. После
    /// освобождения занятое становится `-1`.
    fn region_counters(&self, region: &Value) -> Result<(Address, i128, i128), Trap> {
        let Value::Pointer(address) = region else {
            return Err(Trap::MalformedProgram(format!("{region} is not a region")));
        };
        match self.at(address)? {
            Value::Struct(fields) => match fields.as_slice() {
                [Value::Integer(used), Value::Integer(capacity)] if *used >= 0 => {
                    Ok((address.clone(), *used, *capacity))
                }
                [Value::Integer(_), Value::Integer(_)] => Err(Trap::MalformedProgram(
                    "a region is used after it was released".to_string(),
                )),
                _ => Err(Trap::MalformedProgram("not a region".to_string())),
            },
            other => Err(Trap::MalformedProgram(format!("{other} is not a region"))),
        }
    }

    /// Те же правила, что у машинного кода: смещение выравнивается под элемент, массив
    /// помещается целиком или не выделяется вовсе (`MemoryError.RegionFull`).
    fn allocate_in_region(
        &mut self,
        region: &Value,
        elements: Vec<Value>,
        element_type: &IrType,
        result: EnumId,
    ) -> Result<Value, Trap> {
        let count = elements.len() as i128;
        let (address, used, capacity) = self.region_counters(region)?;
        let element = self.layout.layout_of(element_type);
        let alignment = i128::from(element.alignment.max(1));
        let offset = (used + alignment - 1) / alignment * alignment;
        let end = count
            .checked_mul(i128::from(element.size))
            .and_then(|size| size.checked_add(offset));
        match end {
            Some(end) if end <= capacity => {
                *self.at_mut(&address)? =
                    Value::Struct(vec![Value::Integer(end), Value::Integer(capacity)]);
                let array = self.allocate_array(elements);
                if let Value::Array { storage, .. } = &array {
                    self.region_array_places.insert(
                        storage.cell,
                        (address.clone(), end, i128::from(element.size)),
                    );
                }
                Ok(Value::Variant {
                    tag: self.variant_index(result, "Ok")?,
                    payload: vec![array],
                })
            }
            _ => {
                let error_tag = self.variant_index(result, "Error")?;
                let memory_error = match self.module.enums[result.0].variants[error_tag]
                    .payload
                    .first()
                {
                    Some(IrType::Enum(layout)) => *layout,
                    _ => {
                        return Err(Trap::MalformedProgram(
                            "`MemoryError` is missing".to_string(),
                        ));
                    }
                };
                Ok(Value::Variant {
                    tag: error_tag,
                    payload: vec![Value::Variant {
                        tag: self.variant_index(memory_error, "RegionFull")?,
                        payload: Vec::new(),
                    }],
                })
            }
        }
    }

    /// Новый текст в регионе: те же правила, что у машинного кода — байты текста подряд
    /// (выравнивание 1); не помещается — `Error(RegionFull)`.
    fn text_in_region(
        &mut self,
        region: &Value,
        text: String,
        result: EnumId,
    ) -> Result<Value, Trap> {
        let (address, used, capacity) = self.region_counters(region)?;
        let end = used + text.len() as i128;
        if end > capacity {
            return self.region_full(result);
        }
        *self.at_mut(&address)? =
            Value::Struct(vec![Value::Integer(end), Value::Integer(capacity)]);
        Ok(Value::Variant {
            tag: self.variant_index(result, "Ok")?,
            payload: vec![Value::Text(Rc::from(text.as_str()))],
        })
    }

    /// `Error(MemoryError.RegionFull)` с раскладкой `result`.
    fn region_full(&self, result: EnumId) -> Result<Value, Trap> {
        self.error_variant(result, "RegionFull")
    }

    /// `Error(reason)` с раскладкой `result`: `reason` — вариант без данных перечисления
    /// ошибок (`MemoryError`, `TextError`).
    /// Вывод звука — настоящий (звуковая карта или вывод без неё), как экран.
    fn audio(
        &mut self,
        request: AudioRequest,
        arguments: &[ValueId],
        result: Option<EnumId>,
        values: &[Option<Value>],
    ) -> Result<Value, Trap> {
        match (request, arguments) {
            (AudioRequest::Open, [rate]) => {
                let Value::Integer(rate) = get(values, *rate)? else {
                    return Err(Trap::MalformedProgram(
                        "the rate is not a number".to_string(),
                    ));
                };
                let result = result.ok_or_else(|| {
                    Trap::MalformedProgram("`audio open` gives a `Result`".to_string())
                })?;
                match audio_output::open(rate as u32) {
                    Ok(()) => Ok(Value::Variant {
                        tag: self.variant_index(result, "Ok")?,
                        payload: Vec::new(),
                    }),
                    Err(error) => self.error_variant(result, audio_error_name(error)),
                }
            }
            (AudioRequest::FramesWanted, []) => {
                Ok(Value::Integer(audio_output::frames_wanted() as i128))
            }
            (AudioRequest::Write, [samples]) => {
                let samples = self
                    .array_elements(&get(values, *samples)?)?
                    .iter()
                    .map(|sample| match sample {
                        Value::Float(sample) => Ok(*sample as f32),
                        other => Err(Trap::MalformedProgram(format!("{other} is not a sample"))),
                    })
                    .collect::<Result<Vec<f32>, Trap>>()?;
                Ok(Value::Integer(audio_output::write(&samples) as i128))
            }
            (AudioRequest::IsOpen, []) => Ok(Value::Boolean(audio_output::is_open())),
            (AudioRequest::Close, []) => {
                audio_output::close();
                Ok(Value::Unit)
            }
            _ => Err(Trap::MalformedProgram(format!(
                "`audio {}` with wrong values",
                request.name()
            ))),
        }
    }

    /// Сеть — настоящая, как файлы и часы. Ответ — число (`NetworkRequest`).
    fn network(
        &mut self,
        request: NetworkRequest,
        arguments: &[ValueId],
        values: &[Option<Value>],
    ) -> Result<Value, Trap> {
        let number = |value: ValueId| match get(values, value)? {
            Value::Integer(number) => Ok(number),
            other => Err(Trap::MalformedProgram(format!("{other} is not a number"))),
        };
        let failure =
            |error: network::NetworkError| Value::Integer(-2 - i128::from(error.number()));
        if let Some(tcp) = request.tcp_number() {
            return self.tcp_request(request, tcp, arguments, values);
        }
        match (request, arguments) {
            (NetworkRequest::UdpOpen, [port]) => {
                let port = u16::try_from(number(*port)?).unwrap_or(u16::MAX);
                Ok(match network::udp_open(port) {
                    Ok(socket) => Value::Integer(i128::from(socket)),
                    Err(error) => failure(error),
                })
            }
            (NetworkRequest::UdpPort, [socket]) => {
                Ok(match network::udp_port(number(*socket)? as u64) {
                    Ok(port) => Value::Integer(i128::from(port)),
                    Err(error) => failure(error),
                })
            }
            (NetworkRequest::UdpSend, [socket, high, low, port, bytes]) => {
                let to = network::Address::from_halves(
                    number(*high)? as u64,
                    number(*low)? as u64,
                    number(*port)? as u16,
                );
                let bytes = self.byte_elements(&get(values, *bytes)?)?;
                Ok(
                    match network::udp_send(number(*socket)? as u64, to, &bytes) {
                        Ok(sent) => Value::Integer(sent as i128),
                        Err(error) => failure(error),
                    },
                )
            }
            (NetworkRequest::UdpReceive, [socket, buffer]) => {
                let buffer = get(values, *buffer)?;
                let mut bytes = vec![0u8; self.array_elements(&buffer)?.len()];
                match network::udp_receive(number(*socket)? as u64, &mut bytes) {
                    Ok(Some((count, _))) => {
                        let count = count.min(bytes.len());
                        self.write_elements(
                            &buffer,
                            bytes[..count]
                                .iter()
                                .map(|byte| Value::Integer(i128::from(*byte))),
                        )?;
                        Ok(Value::Integer(count as i128))
                    }
                    Ok(None) => Ok(Value::Integer(-1)),
                    Err(error) => Ok(failure(error)),
                }
            }
            (NetworkRequest::UdpSender, [part]) => {
                let part = number(*part)? as u64;
                Ok(Value::Integer(i128::from(
                    network::last_sender().part(part),
                )))
            }
            (NetworkRequest::UdpClose, [socket]) => {
                network::udp_close(number(*socket)? as u64);
                Ok(Value::Unit)
            }
            (NetworkRequest::Resolve, [name]) => {
                let name = text_value(&get(values, *name)?)?;
                Ok(match network::resolve_and_keep(&name) {
                    Ok(count) => Value::Integer(count as i128),
                    Err(error) => failure(error),
                })
            }
            (NetworkRequest::ResolvedAddress, [found, part]) => {
                let address = network::resolved(number(*found)? as usize);
                let part = number(*part)? as u64;
                Ok(Value::Integer(i128::from(
                    address.map_or(0, |address| address.part(part)),
                )))
            }
            _ => Err(Trap::MalformedProgram(format!(
                "`network {}` with wrong values",
                request.name()
            ))),
        }
    }

    /// Просьба TCP (`network::tcp_call`): числа — по порядку, массив байтов — что отправить
    /// или куда принять.
    fn tcp_request(
        &mut self,
        request: NetworkRequest,
        tcp: u32,
        arguments: &[ValueId],
        values: &[Option<Value>],
    ) -> Result<Value, Trap> {
        let mut numbers = Vec::new();
        let mut array = None;
        for argument in arguments {
            match get(values, *argument)? {
                Value::Integer(number) => numbers.push(number as u64),
                other => array = Some(other),
            }
        }
        let (handle, rest) = match request {
            NetworkRequest::TcpListen | NetworkRequest::TcpConnect => (0, &numbers[..]),
            _ => match numbers.split_first() {
                Some((handle, rest)) => (*handle, rest),
                None => {
                    return Err(Trap::MalformedProgram(format!(
                        "`network {}` without a socket",
                        request.name()
                    )));
                }
            },
        };
        let value = |position: usize| rest.get(position).copied().unwrap_or(0);
        let mut bytes = match (&array, request) {
            (Some(array), NetworkRequest::TcpSend) => self.byte_elements(array)?,
            (Some(array), _) => vec![0u8; self.array_elements(array)?.len()],
            (None, _) => Vec::new(),
        };
        let answer = network::tcp_call(tcp, handle, [value(0), value(1), value(2)], &mut bytes);
        if request == NetworkRequest::TcpReceive
            && answer > 0
            && let Some(array) = &array
        {
            let count = (answer as usize).min(bytes.len());
            self.write_elements(
                array,
                bytes[..count]
                    .iter()
                    .map(|byte| Value::Integer(i128::from(*byte))),
            )?;
        }
        Ok(match request {
            NetworkRequest::TcpClose => Value::Unit,
            NetworkRequest::TcpPeer => Value::Integer(i128::from(answer as u64)),
            _ => Value::Integer(i128::from(answer)),
        })
    }

    /// Байты массива `uint8`.
    fn byte_elements(&self, handle: &Value) -> Result<Vec<u8>, Trap> {
        self.array_elements(handle)?
            .iter()
            .map(|byte| match byte {
                Value::Integer(byte) => Ok(*byte as u8),
                other => Err(Trap::MalformedProgram(format!("{other} is not a byte"))),
            })
            .collect()
    }

    /// Записывает значения в начало массива (сколько поместится).
    fn write_elements(
        &mut self,
        handle: &Value,
        new_values: impl IntoIterator<Item = Value>,
    ) -> Result<(), Trap> {
        let Value::Array {
            storage,
            start,
            count,
        } = handle
        else {
            return Err(Trap::MalformedProgram(format!("{handle} is not an array")));
        };
        let (start, count) = (*start, *count);
        match self.at_mut(storage)? {
            Value::Elements(elements) => {
                for (place, value) in new_values.into_iter().take(count).enumerate() {
                    if let Some(element) = elements.get_mut(start + place) {
                        *element = value;
                    }
                }
                Ok(())
            }
            other => Err(Trap::MalformedProgram(format!(
                "{other} is not array storage"
            ))),
        }
    }

    /// Экран и ввод — настоящие (окно или экран без окна), как файлы и часы.
    fn screen(
        &mut self,
        request: ScreenRequest,
        arguments: &[ValueId],
        result: Option<EnumId>,
        values: &[Option<Value>],
    ) -> Result<Value, Trap> {
        let number = |value: Value| match value {
            Value::Integer(number) => Ok(number),
            other => Err(Trap::MalformedProgram(format!("{other} is not a number"))),
        };
        let outcome = match (request, arguments) {
            (ScreenRequest::Open, [width, height, title]) => {
                let width = number(get(values, *width)?)? as u32;
                let height = number(get(values, *height)?)? as u32;
                let title = text_value(&get(values, *title)?)?;
                screen::open(width, height, &title)
            }
            (ScreenRequest::Show, [texels, width, height, srgb]) => {
                let pixels = self
                    .array_elements(&get(values, *texels)?)?
                    .iter()
                    .map(|texel| number(texel.clone()).map(|texel| texel as u32))
                    .collect::<Result<Vec<u32>, Trap>>()?;
                let width = number(get(values, *width)?)? as u32;
                let height = number(get(values, *height)?)? as u32;
                let srgb = matches!(get(values, *srgb)?, Value::Boolean(true));
                screen::show(&pixels, width, height, srgb)
            }
            (ScreenRequest::IsOpen, []) => return Ok(Value::Boolean(screen::is_open())),
            (ScreenRequest::IsInBackground, []) => {
                return Ok(Value::Boolean(screen::is_in_background()));
            }
            (ScreenRequest::IsKeyDown, [key]) => {
                let key = number(get(values, *key)?)? as u32;
                return Ok(Value::Boolean(screen::is_key_down(key)));
            }
            (ScreenRequest::WasKeyPressed, [key]) => {
                let key = number(get(values, *key)?)? as u32;
                return Ok(Value::Boolean(screen::was_key_pressed(key)));
            }
            (ScreenRequest::MouseX | ScreenRequest::MouseY, []) => {
                let vertical = request == ScreenRequest::MouseY;
                return Ok(Value::Float(f64::from(screen::mouse(vertical))));
            }
            (ScreenRequest::MouseWheel, []) => {
                return Ok(Value::Float(f64::from(screen::mouse_wheel())));
            }
            (ScreenRequest::MouseMovementX | ScreenRequest::MouseMovementY, []) => {
                let vertical = request == ScreenRequest::MouseMovementY;
                return Ok(Value::Float(f64::from(screen::mouse_movement(vertical))));
            }
            (ScreenRequest::TypedText, []) => {
                return Ok(Value::Text(screen::typed_text().into()));
            }
            (ScreenRequest::GamepadConnected, [player]) => {
                let player = number(get(values, *player)?)? as u32;
                return Ok(Value::Boolean(screen::gamepad_connected(player)));
            }
            (
                ScreenRequest::GamepadButtonDown | ScreenRequest::GamepadButtonPressed,
                [player, button],
            ) => {
                let player = number(get(values, *player)?)? as u32;
                let button = number(get(values, *button)?)? as u32;
                return Ok(Value::Boolean(
                    if request == ScreenRequest::GamepadButtonDown {
                        screen::gamepad_button_down(player, button)
                    } else {
                        screen::gamepad_button_pressed(player, button)
                    },
                ));
            }
            (ScreenRequest::GamepadAxis, [player, axis]) => {
                let player = number(get(values, *player)?)? as u32;
                let axis = number(get(values, *axis)?)? as u32;
                return Ok(Value::Float(f64::from(screen::gamepad_axis(player, axis))));
            }
            (ScreenRequest::GamepadVibrate, [player, low, high]) => {
                let player = number(get(values, *player)?)? as u32;
                let float = |value: Value| match value {
                    Value::Float(value) => Ok(value as f32),
                    other => Err(Trap::MalformedProgram(format!("{other} is not a number"))),
                };
                let low = float(get(values, *low)?)?;
                let high = float(get(values, *high)?)?;
                screen::gamepad_vibrate(player, low, high);
                return Ok(Value::Unit);
            }
            (ScreenRequest::CaptureMouse, [captured]) => {
                screen::capture_mouse(matches!(get(values, *captured)?, Value::Boolean(true)));
                return Ok(Value::Unit);
            }
            (ScreenRequest::Close, []) => {
                screen::close();
                return Ok(Value::Unit);
            }
            _ => {
                return Err(Trap::MalformedProgram(format!(
                    "`screen {}` with wrong values",
                    request.name()
                )));
            }
        };
        let result = result.ok_or_else(|| {
            Trap::MalformedProgram("`screen` open and show give a `Result`".to_string())
        })?;
        match outcome {
            Ok(()) => Ok(Value::Variant {
                tag: self.variant_index(result, "Ok")?,
                payload: Vec::new(),
            }),
            Err(error) => self.error_variant(result, screen_error_name(error)),
        }
    }

    fn error_variant(&self, result: EnumId, reason: &str) -> Result<Value, Trap> {
        let error_tag = self.variant_index(result, "Error")?;
        let Some(IrType::Enum(error_enum)) = self.module.enums[result.0].variants[error_tag]
            .payload
            .first()
        else {
            return Err(Trap::MalformedProgram(
                "the error enum is missing".to_string(),
            ));
        };
        Ok(Value::Variant {
            tag: error_tag,
            payload: vec![Value::Variant {
                tag: self.variant_index(*error_enum, reason)?,
                payload: Vec::new(),
            }],
        })
    }

    fn variant_index(&self, layout: EnumId, name: &str) -> Result<usize, Trap> {
        self.module
            .enums
            .get(layout.0)
            .and_then(|layout| {
                layout
                    .variants
                    .iter()
                    .position(|variant| variant.name == name)
            })
            .ok_or_else(|| Trap::MalformedProgram(format!("no variant `{name}`")))
    }

    fn some(&self, layout: EnumId, value: Value) -> Result<Value, Trap> {
        Ok(Value::Variant {
            tag: self.variant_index(layout, "Some")?,
            payload: vec![value],
        })
    }

    fn none(&self, layout: EnumId) -> Result<Value, Trap> {
        Ok(Value::Variant {
            tag: self.variant_index(layout, "None")?,
            payload: Vec::new(),
        })
    }

    // ----- Преобразования -----

    fn convert(
        &self,
        source: Value,
        source_type: &IrType,
        target_type: &IrType,
        mode: ConversionMode,
    ) -> Result<Value, Trap> {
        if mode == ConversionMode::Bits {
            // Дробные хранятся как `f64`; `float32` — точно представимым, поэтому его биты
            // восстанавливаются без потерь.
            return match (source, target_type) {
                (Value::Float(value), IrType::Integer(_)) if *source_type == IrType::Float32 => {
                    Ok(Value::Integer(i128::from((value as f32).to_bits())))
                }
                (Value::Float(value), IrType::Integer(_)) => {
                    Ok(Value::Integer(i128::from(value.to_bits())))
                }
                (Value::Integer(bits), IrType::Float32) => {
                    Ok(Value::Float(f64::from(f32::from_bits(bits as u32))))
                }
                (Value::Integer(bits), IrType::Float64) => {
                    Ok(Value::Float(f64::from_bits(bits as u64)))
                }
                (other, _) => Err(Trap::MalformedProgram(format!(
                    "cannot take the bits of {other}"
                ))),
            };
        }
        // Для `FromChecked` результат — `Option`, а нужный числовой тип — его значение `Some`.
        let numeric_target = match mode {
            ConversionMode::Exact
            | ConversionMode::Wrapping
            | ConversionMode::Nearest
            | ConversionMode::Bits => target_type.clone(),
            ConversionMode::Checked(layout) => {
                let some = self.variant_index(layout, "Some")?;
                self.module.enums[layout.0].variants[some].payload[0].clone()
            }
        };
        let number = match source {
            Value::Integer(value) => Number::Integer(value),
            Value::Float(value) => Number::Float(value),
            other => return Err(Trap::MalformedProgram(format!("cannot convert {other}"))),
        };
        // Одно округление, как у команды процессора: `as f32` прямо из исходного числа.
        match (mode, number, &numeric_target) {
            (ConversionMode::Wrapping, Number::Integer(value), IrType::Integer(target)) => {
                return Ok(Value::Integer(target.wrap(value)));
            }
            (ConversionMode::Nearest, Number::Integer(value), IrType::Float32) => {
                return Ok(Value::Float(f64::from(value as f32)));
            }
            (ConversionMode::Nearest, Number::Integer(value), IrType::Float64) => {
                return Ok(Value::Float(value as f64));
            }
            (ConversionMode::Nearest, Number::Float(value), IrType::Float32) => {
                return Ok(Value::Float(f64::from(value as f32)));
            }
            (ConversionMode::Nearest, Number::Float(value), IrType::Float64) => {
                return Ok(Value::Float(value));
            }
            (ConversionMode::Wrapping | ConversionMode::Nearest, _, _) => {
                return Err(Trap::MalformedProgram(
                    "a conversion between unsuitable types".to_string(),
                ));
            }
            _ => {}
        }
        let converted =
            convert_number(number, source_type, &numeric_target).map(|number| match number {
                Number::Integer(value) => Value::Integer(value),
                Number::Float(value) => Value::Float(value),
            });
        match mode {
            ConversionMode::Exact
            | ConversionMode::Wrapping
            | ConversionMode::Nearest
            | ConversionMode::Bits => converted.ok_or_else(|| {
                Trap::MalformedProgram("an exact conversion lost the value".to_string())
            }),
            ConversionMode::Checked(layout) => match converted {
                Some(value) => self.some(layout, value),
                None => self.none(layout),
            },
        }
    }
}

fn get(values: &[Option<Value>], value: ValueId) -> Result<Value, Trap> {
    values.get(value.0).cloned().flatten().ok_or_else(|| {
        Trap::MalformedProgram(format!("v{} is used before it is computed", value.0))
    })
}

fn unary(operator: UnaryOperator, operand: Value, result_type: &IrType) -> Result<Value, Trap> {
    match (operator, operand, result_type) {
        (
            UnaryOperator::Negate | UnaryOperator::BitwiseNot,
            Value::Integer(value),
            IrType::Integer(integer),
        ) => arithmetic::integer_unary(operator, value, *integer)
            .map(Value::Integer)
            .map_err(trap_from),
        (UnaryOperator::Negate, Value::Float(value), _) => Ok(Value::Float(-value)),
        (UnaryOperator::Negate, Value::Vector(lanes), _) => {
            Ok(Value::Vector(lanes.iter().map(|lane| -lane).collect()))
        }
        (UnaryOperator::LogicalNot, Value::Boolean(value), _) => Ok(Value::Boolean(!value)),
        (_, operand, _) => Err(Trap::MalformedProgram(format!(
            "unary operation on {operand}"
        ))),
    }
}

/// Значение видом, как его показывает `Console.Print` (`text_format`).
/// Имя типа для показа: без префикса модуля и аргументов обобщения — как в литерале
/// (`Point`, а не `game.Point`; так же печатает `Console.Print`).
fn trace_display_name(name: &str) -> &str {
    let name = name.rsplit('.').next().unwrap_or(name);
    match name.find('<') {
        Some(at) => &name[..at],
        None => name,
    }
}

fn show_value(value: Value, value_type: &IrType) -> Result<String, Trap> {
    Ok(match value {
        Value::Integer(number) => text_format::format_integer(number),
        Value::Float(number) => text_format::format_float(number, *value_type == IrType::Float32),
        Value::Boolean(flag) => text_format::format_boolean(flag),
        Value::Text(text) => text.to_string(),
        Value::Vector(lanes) => text_format::format_vector(&lanes),
        other => return Err(Trap::MalformedProgram(format!("cannot show {other}"))),
    })
}

/// Как `show_value`, но дробные — с `digits` цифрами после точки (`{time:2}`).
fn show_value_with(value: Value, value_type: &IrType, digits: Option<u8>) -> Result<String, Trap> {
    Ok(match (value, digits) {
        (Value::Float(number), Some(_)) => {
            text_format::format_float_digits(number, *value_type == IrType::Float32, digits)
        }
        (Value::Vector(lanes), Some(_)) => text_format::format_vector_digits(&lanes, digits),
        (value, _) => show_value(value, value_type)?,
    })
}

/// Адрес регистра устройства: начало блока (`u64`) плюс смещение регистра.
fn device_address(base: &Value, offset: u64) -> Result<u64, Trap> {
    match base {
        Value::Integer(base) => Ok((*base as u64).wrapping_add(offset)),
        other => Err(Trap::MalformedProgram(format!("{other} is not an address"))),
    }
}

/// Математическая функция для числа или вектора (по каждому числу; `Dot` — одно число).
fn math_function(
    function: MathFunction,
    arguments: &[Value],
    operand_type: &IrType,
) -> Result<Value, Trap> {
    let malformed = || Trap::MalformedProgram(format!("`{}` on {arguments:?}", function.name()));
    let lanes = |function: MathFunction, first: &[f64], second: Option<&[f64]>| {
        first
            .iter()
            .enumerate()
            .map(|(index, lane)| {
                let other = second.and_then(|second| second.get(index)).copied();
                arithmetic::float_math(function, *lane, other.unwrap_or(0.0), &IrType::Float32)
            })
            .collect::<Option<Vec<f64>>>()
            .map(Value::Vector)
    };
    let result = match arguments {
        [Value::Vector(left), Value::Vector(right)] if function == MathFunction::Dot => {
            Some(Value::Float(arithmetic::vector_dot(left, right)))
        }
        [Value::Float(value)] => {
            arithmetic::float_math(function, *value, 0.0, operand_type).map(Value::Float)
        }
        [Value::Float(first), Value::Float(second)] => {
            arithmetic::float_math(function, *first, *second, operand_type).map(Value::Float)
        }
        [Value::Integer(value)] if function.is_bit_counting() => {
            let IrType::Integer(integer) = operand_type else {
                return Err(malformed());
            };
            // Биты числа в его ширине: у отрицательных — дополнительный код.
            let bits = integer.bits;
            let pattern = (*value as u128) & (u128::MAX >> (128 - bits));
            let count = match function {
                MathFunction::CountOnes => pattern.count_ones(),
                MathFunction::LeadingZeros => pattern.leading_zeros() - (128 - bits),
                _ => pattern.trailing_zeros().min(bits),
            };
            Some(Value::Integer(i128::from(count)))
        }
        // Целые хранятся точными значениями своего типа, поэтому сравнение одно на все типы.
        [Value::Integer(first), Value::Integer(second)] => match function {
            MathFunction::Minimum => Some(Value::Integer(*first.min(second))),
            MathFunction::Maximum => Some(Value::Integer(*first.max(second))),
            _ => None,
        },
        [Value::Vector(first)] => lanes(function, first, None),
        [Value::Vector(first), Value::Vector(second)] => lanes(function, first, Some(second)),
        _ => None,
    };
    result.ok_or_else(malformed)
}

fn trap_from(failure: ArithmeticFailure) -> Trap {
    match failure {
        ArithmeticFailure::Overflow { operation } => Trap::Overflow { operation },
        ArithmeticFailure::DivisionByZero => Trap::DivisionByZero,
        ArithmeticFailure::ShiftTooLarge { amount, bits } => Trap::ShiftTooLarge { amount, bits },
    }
}

fn compare(comparison: Comparison, left: &Value, right: &Value) -> Result<Value, Trap> {
    let result = match (left, right) {
        (Value::Integer(left), Value::Integer(right)) => {
            arithmetic::compare_ordered(comparison, left, right)
        }
        (Value::Float(left), Value::Float(right)) => {
            arithmetic::compare_ordered(comparison, left, right)
        }
        // Текст упорядочен по байтам UTF-8 — так же сравнивает `str` в Rust.
        (Value::Text(left), Value::Text(right)) => {
            arithmetic::compare_ordered(comparison, left, right)
        }
        // Остальное (логические значения, текст, варианты) сравнивается только на равенство.
        _ => match comparison {
            Comparison::Equal => left == right,
            Comparison::NotEqual => left != right,
            _ => {
                return Err(Trap::MalformedProgram(format!(
                    "cannot order {left} and {right}"
                )));
            }
        },
    };
    Ok(Value::Boolean(result))
}

fn text_value(value: &Value) -> Result<Rc<str>, Trap> {
    match value {
        Value::Text(text) => Ok(text.clone()),
        other => Err(Trap::MalformedProgram(format!("{other} is not a text"))),
    }
}

/// Вариант `AudioError`.
fn audio_error_name(error: audio_output::AudioError) -> &'static str {
    match error {
        audio_output::AudioError::Unavailable => "Unavailable",
        audio_output::AudioError::AlreadyOpen => "AlreadyOpen",
        audio_output::AudioError::NotOpen => "NotOpen",
        audio_output::AudioError::Failed => "Failed",
    }
}

/// Вариант `ScreenError`.
fn screen_error_name(error: screen::ScreenError) -> &'static str {
    match error {
        screen::ScreenError::Unavailable => "Unavailable",
        screen::ScreenError::AlreadyOpen => "AlreadyOpen",
        screen::ScreenError::NotOpen => "NotOpen",
        screen::ScreenError::Failed => "Failed",
    }
}

/// Вариант `FileError` для ошибки системы.
fn file_error_name(error: &std::io::Error) -> &'static str {
    match error.kind() {
        std::io::ErrorKind::NotFound => "NotFound",
        std::io::ErrorKind::PermissionDenied => "AccessDenied",
        _ => "Failed",
    }
}

/// Места вызовов задачи: у каждой рамки, кроме последней, последняя выполненная команда —
/// вызов следующей.
fn callers_of(task: &Task) -> Vec<intermediate_representation::SourcePosition> {
    let count = task.frames.len();
    task.frames
        .iter()
        .take(count.saturating_sub(1))
        .rev()
        .filter_map(|frame| {
            let block = frame.function.blocks.get(frame.block.0)?;
            block
                .instructions
                .get(frame.position.checked_sub(1)?)?
                .position
        })
        .collect()
}
