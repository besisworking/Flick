//! Перевод IR в машинный код через Cranelift (решения 22 и 24).
//!
//! Этот модуль только *создаёт* код: он работает с любым `cranelift_module::Module` — с
//! модулем, который сразу запускает код в памяти (`native_execution`), или (позже) с
//! модулем, который пишет объектный файл для сборки программы и ядра.
//!
//! ## Как значения IR живут в машинном коде
//!
//! - **Простые значения** (числа, `boolean`, адреса) — в регистрах. `boolean` — байт 0 или 1.
//! - **Составные значения** (структуры, перечисления, ручки массивов и текста) — в памяти
//!   функции; в регистре лежит их адрес. Значение SSA не меняется, поэтому каждой команде,
//!   которая создаёт составное значение, отведено своё место. Раскладка — `DataLayout`.
//! - **Параметр блока составного типа** получает своё место; при переходе значение
//!   копируется туда (через промежуточное место, чтобы переходы вида `jump b(y, x)` не
//!   портили друг друга).
//! - **Вызовы.** Составные аргументы передаются адресом. Составной результат вызывающий
//!   принимает в своё место, адрес которого передаёт первым скрытым аргументом.
//!   Передача маленьких структур в регистрах (решение 24) — следующий шаг.
//! - **Остановки.** Переполнение, деление на ноль, выход за границы и другие остановки —
//!   вызов функции среды выполнения `flick_runtime_trap(код)`, которая не возвращается.

mod translate;

use std::collections::{HashMap, HashSet};

use cranelift_codegen::ir::{AbiParam, Signature, UserFuncName, types};
use cranelift_frontend::FunctionBuilderContext;
use cranelift_module::{FuncId, Linkage, Module as CodeModule};
use intermediate_representation::{DataLayout, FunctionId, IrType, Module, Operation};

/// Имя функции среды выполнения, которую вызывает остановленная программа.
/// Аргумент — `RuntimeTrap as i32`. Функция не возвращается.
pub const TRAP_HANDLER_NAME: &str = "flick_runtime_trap";

/// Функции среды выполнения для остатка от деления дробных чисел (`a % b` как `fmod` в C):
/// `fn(f32, f32) -> f32` и `fn(f64, f64) -> f64`. Своя среда выполнения, а не libc: ядро
/// Clutch OS работает без libc.
pub const FLOAT32_REMAINDER_NAME: &str = "flick_runtime_float32_remainder";
pub const FLOAT64_REMAINDER_NAME: &str = "flick_runtime_float64_remainder";

/// Причина остановки программы в машинном коде; коды совпадают с аргументом
/// `flick_runtime_trap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum RuntimeTrap {
    Overflow = 1,
    DivisionByZero = 2,
    ShiftTooLarge = 3,
    IndexOutOfBounds = 4,
    IterationLimitExceeded = 5,
    UnreachableReached = 6,
}

impl RuntimeTrap {
    pub fn from_code(code: i32) -> Option<RuntimeTrap> {
        Some(match code {
            1 => RuntimeTrap::Overflow,
            2 => RuntimeTrap::DivisionByZero,
            3 => RuntimeTrap::ShiftTooLarge,
            4 => RuntimeTrap::IndexOutOfBounds,
            5 => RuntimeTrap::IterationLimitExceeded,
            6 => RuntimeTrap::UnreachableReached,
            _ => return None,
        })
    }

    pub fn message(self) -> &'static str {
        match self {
            RuntimeTrap::Overflow => "integer overflow",
            RuntimeTrap::DivisionByZero => "division by zero",
            RuntimeTrap::ShiftTooLarge => "a shift by too many bits",
            RuntimeTrap::IndexOutOfBounds => "an array index out of bounds",
            RuntimeTrap::IterationLimitExceeded => {
                "a loop ran more times than its `maximum_iterations`"
            }
            RuntimeTrap::UnreachableReached => "unreachable code was reached (a compiler bug)",
        }
    }
}

/// Почему функцию не удалось перевести.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeGenerationError {
    pub function: String,
    pub message: String,
}

impl std::fmt::Display for CodeGenerationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "in `{}`: {}", self.function, self.message)
    }
}

/// Переведённые функции: номер в модуле Cranelift для каждой функции IR.
#[derive(Debug, Clone)]
pub struct CompiledFunctions {
    pub functions: HashMap<FunctionId, FuncId>,
}

/// Функции, до которых можно дойти вызовами из `entry` (включая её саму).
pub fn reachable_functions(module: &Module, entry: FunctionId) -> Vec<FunctionId> {
    let mut seen = HashSet::from([entry]);
    let mut order = vec![entry];
    let mut index = 0;
    while index < order.len() {
        let function = &module.functions[order[index].0];
        index += 1;
        for block in &function.blocks {
            for instruction in &block.instructions {
                if let Operation::Call {
                    function: callee, ..
                } = &instruction.operation
                    && seen.insert(*callee)
                {
                    order.push(*callee);
                }
            }
        }
    }
    order
}

/// Составной тип: в машинном коде значение лежит в памяти, в регистре — его адрес.
pub(crate) fn is_aggregate(value_type: &IrType) -> bool {
    matches!(
        value_type,
        IrType::Struct(_) | IrType::Enum(_) | IrType::Array(_) | IrType::Text
    )
}

/// Тип Cranelift для значения IR; `None` — у значения нет представления (`unit`).
pub(crate) fn machine_type(value_type: &IrType, pointer: types::Type) -> Option<types::Type> {
    Some(match value_type {
        IrType::Unit => return None,
        IrType::Boolean => types::I8,
        IrType::Integer(integer) => match integer.bits {
            8 => types::I8,
            16 => types::I16,
            32 => types::I32,
            _ => types::I64,
        },
        IrType::Float32 => types::F32,
        IrType::Float64 => types::F64,
        IrType::Pointer(_)
        | IrType::Struct(_)
        | IrType::Enum(_)
        | IrType::Array(_)
        | IrType::Text => pointer,
    })
}

/// Подпись функции IR в машинном коде (см. описание модуля: составной результат —
/// через скрытый первый аргумент).
pub(crate) fn function_signature<M: CodeModule>(
    target: &M,
    module: &Module,
    function: FunctionId,
) -> Signature {
    let pointer = target.target_config().pointer_type();
    let function = &module.functions[function.0];
    let mut signature = target.make_signature();
    if is_aggregate(&function.return_type) {
        signature.params.push(AbiParam::new(pointer));
    } else if let Some(return_type) = machine_type(&function.return_type, pointer) {
        signature.returns.push(AbiParam::new(return_type));
    }
    for parameter in &function.parameters {
        if let Some(parameter_type) = machine_type(function.value_type(*parameter), pointer) {
            signature.params.push(AbiParam::new(parameter_type));
        }
    }
    signature
}

/// Переводит функции `functions` модуля IR в `target`. Ошибки собираются по всем функциям.
pub fn compile_functions<M: CodeModule>(
    target: &mut M,
    module: &Module,
    functions: &[FunctionId],
) -> Result<CompiledFunctions, Vec<CodeGenerationError>> {
    let layout = DataLayout::new(module);
    let module_error = |function: &str, error: cranelift_module::ModuleError| CodeGenerationError {
        function: function.to_string(),
        message: error.to_string(),
    };

    let mut trap_signature = target.make_signature();
    trap_signature.params.push(AbiParam::new(types::I32));
    let trap_handler = target
        .declare_function(TRAP_HANDLER_NAME, Linkage::Import, &trap_signature)
        .map_err(|error| vec![module_error(TRAP_HANDLER_NAME, error)])?;

    let mut compiled = CompiledFunctions {
        functions: HashMap::new(),
    };
    for function in functions {
        let signature = function_signature(target, module, *function);
        // Имена IR (`engine.math.Max<float32>`) не годятся для компоновщика: функции
        // получают простые имена, а имя IR остаётся для сообщений.
        let name = format!("flick_function_{}", function.0);
        let id = target
            .declare_function(&name, Linkage::Local, &signature)
            .map_err(|error| vec![module_error(&module.functions[function.0].name, error)])?;
        compiled.functions.insert(*function, id);
    }

    let mut errors = Vec::new();
    let mut context = target.make_context();
    for function in functions {
        let id = compiled.functions[function];
        let ir_function = &module.functions[function.0];
        context.func.signature = function_signature(target, module, *function);
        context.func.name = UserFuncName::user(0, id.as_u32());
        // Новый контекст построителя для каждой функции: после ошибки перевода старый мог
        // остаться в середине функции.
        let mut builder_context = FunctionBuilderContext::new();
        let result = translate::translate_function(
            target,
            module,
            &layout,
            &compiled,
            trap_handler,
            *function,
            &mut context,
            &mut builder_context,
        );
        match result {
            Ok(()) => {
                if let Err(error) = target.define_function(id, &mut context) {
                    errors.push(module_error(&ir_function.name, error));
                }
            }
            Err(message) => errors.push(CodeGenerationError {
                function: ir_function.name.clone(),
                message,
            }),
        }
        target.clear_context(&mut context);
    }
    if errors.is_empty() {
        Ok(compiled)
    } else {
        Err(errors)
    }
}

/// Создаёт «переходник» для запуска функции из Rust: `extern "C" fn(аргументы: *const u64,
/// результат: *mut u64)`. Каждый аргумент — 64 бита (целые расширены, `float32` хранится
/// как `float64`), результат записывается так же. Только для функций с простыми
/// параметрами и результатом.
pub fn define_entry_trampoline<M: CodeModule>(
    target: &mut M,
    module: &Module,
    compiled: &CompiledFunctions,
    function: FunctionId,
) -> Result<FuncId, CodeGenerationError> {
    let ir_function = &module.functions[function.0];
    let error = |message: String| CodeGenerationError {
        function: ir_function.name.clone(),
        message,
    };
    let pointer = target.target_config().pointer_type();
    let mut signature = target.make_signature();
    signature.params.push(AbiParam::new(pointer));
    signature.params.push(AbiParam::new(pointer));
    let id = target
        .declare_function("flick_entry_trampoline", Linkage::Local, &signature)
        .map_err(|module_error| error(module_error.to_string()))?;

    let callee = compiled
        .functions
        .get(&function)
        .copied()
        .ok_or_else(|| error("the function was not compiled".to_string()))?;
    let mut context = target.make_context();
    context.func.signature = signature;
    context.func.name = UserFuncName::user(0, id.as_u32());
    let mut builder_context = FunctionBuilderContext::new();
    translate::build_trampoline(
        target,
        ir_function,
        callee,
        &mut context,
        &mut builder_context,
    )
    .map_err(error)?;
    target
        .define_function(id, &mut context)
        .map_err(|module_error| error(module_error.to_string()))?;
    Ok(id)
}
