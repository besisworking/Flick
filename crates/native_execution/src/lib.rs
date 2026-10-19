//! Запуск программы Flick машинным кодом прямо в памяти (JIT).
//!
//! Функция и всё, что она вызывает, переводятся в машинный код (`machine_code`), код
//! размещается в памяти и вызывается через «переходник» с одним простым видом:
//! `extern "C" fn(аргументы: *const u64, результат: *mut u64)`.
//!
//! **Небезопасный код** — только в `call_trampoline` (решение 23): вызов функции по адресу,
//! который компилятор Rust проверить не может. Всё остальное — обычный безопасный Rust.
//!
//! **Остановка программы** (переполнение, выход за границы...) вызывает
//! `flick_runtime_trap`: она печатает причину и завершает процесс с кодом 101. Вернуться в
//! Rust через кадры машинного кода нельзя, поэтому остановка проверяется тестами в
//! отдельном процессе (`flick run --native`).

use cranelift_codegen::settings::{self, Configurable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::default_libcall_names;
use intermediate_representation::{FunctionId, IrType, Module};
use machine_code::{
    CodeGenerationError, FLOAT32_REMAINDER_NAME, FLOAT64_REMAINDER_NAME, RuntimeTrap,
    TRAP_HANDLER_NAME, compile_functions, define_entry_trampoline, reachable_functions,
};

/// Код завершения процесса при остановке программы Flick.
pub const TRAP_EXIT_CODE: i32 = 101;

/// Значение, которое передаётся в функцию или возвращается из неё.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NativeValue {
    Unit,
    Boolean(bool),
    Integer(i128),
    Float(f64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionError {
    /// Какие-то функции пока нельзя перевести в машинный код.
    Compilation(Vec<CodeGenerationError>),
    /// Процессор не поддерживается или аргументы не подходят.
    Setup(String),
}

impl std::fmt::Display for ExecutionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecutionError::Compilation(errors) => {
                let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
                write!(
                    formatter,
                    "cannot compile to machine code:\n  {}",
                    lines.join("\n  ")
                )
            }
            ExecutionError::Setup(message) => write!(formatter, "{message}"),
        }
    }
}

/// Обработчик остановки для машинного кода. Не возвращается: возврат в код, который
/// нарушил правило языка, невозможен.
extern "C" fn flick_runtime_trap(code: i32) -> ! {
    let reason = RuntimeTrap::from_code(code).map_or("an unknown reason", RuntimeTrap::message);
    eprintln!("the program stopped: {reason}");
    std::process::exit(TRAP_EXIT_CODE)
}

extern "C" fn flick_runtime_float32_remainder(left: f32, right: f32) -> f32 {
    left % right
}

extern "C" fn flick_runtime_float64_remainder(left: f64, right: f64) -> f64 {
    left % right
}

/// Функция, переведённая в машинный код и готовая к запуску.
pub struct CompiledProgram {
    /// Модуль владеет памятью с кодом: пока он жив, адрес переходника действителен.
    _module: JITModule,
    trampoline: *const u8,
    parameter_types: Vec<IrType>,
    return_type: IrType,
    name: String,
}

impl CompiledProgram {
    /// Переводит функцию и всё, что она вызывает, в машинный код.
    pub fn compile(
        module: &Module,
        function: FunctionId,
    ) -> Result<CompiledProgram, ExecutionError> {
        let ir_function = &module.functions[function.0];
        let mut jit = create_jit_module()?;
        let functions = reachable_functions(module, function);
        let compiled =
            compile_functions(&mut jit, module, &functions).map_err(ExecutionError::Compilation)?;
        let trampoline = define_entry_trampoline(&mut jit, module, &compiled, function)
            .map_err(|error| ExecutionError::Compilation(vec![error]))?;
        jit.finalize_definitions()
            .map_err(|error| ExecutionError::Setup(error.to_string()))?;
        let address = jit.get_finalized_function(trampoline);
        Ok(CompiledProgram {
            _module: jit,
            trampoline: address,
            parameter_types: ir_function
                .parameters
                .iter()
                .map(|parameter| ir_function.value_type(*parameter).clone())
                .collect(),
            return_type: ir_function.return_type.clone(),
            name: ir_function.name.clone(),
        })
    }

    /// Выполняет функцию. Остановка программы завершает процесс (см. описание модуля).
    pub fn run(&self, arguments: &[NativeValue]) -> Result<NativeValue, ExecutionError> {
        if arguments.len() != self.parameter_types.len() {
            return Err(ExecutionError::Setup(format!(
                "`{}` takes {} argument(s), got {}",
                self.name,
                self.parameter_types.len(),
                arguments.len()
            )));
        }
        let encoded: Vec<u64> = arguments
            .iter()
            .zip(&self.parameter_types)
            .map(|(argument, parameter_type)| encode_argument(*argument, parameter_type))
            .collect::<Result<_, _>>()?;
        let mut result: u64 = 0;
        call_trampoline(self.trampoline, &encoded, &mut result);
        Ok(decode_result(result, &self.return_type))
    }
}

/// Переводит функцию в машинный код и сразу выполняет её.
pub fn run_function(
    module: &Module,
    function: FunctionId,
    arguments: &[NativeValue],
) -> Result<NativeValue, ExecutionError> {
    CompiledProgram::compile(module, function)?.run(arguments)
}

fn create_jit_module() -> Result<JITModule, ExecutionError> {
    let mut flags = settings::builder();
    let setup = |error: String| ExecutionError::Setup(error);
    // Цель Flick — скорость: оптимизации Cranelift включены.
    flags
        .set("opt_level", "speed")
        .map_err(|error| setup(error.to_string()))?;
    flags
        .set("use_colocated_libcalls", "false")
        .map_err(|error| setup(error.to_string()))?;
    flags
        .set("is_pic", "false")
        .map_err(|error| setup(error.to_string()))?;
    let isa = cranelift_native::builder()
        .map_err(|error| setup(format!("this processor is not supported: {error}")))?
        .finish(settings::Flags::new(flags))
        .map_err(|error| setup(error.to_string()))?;
    let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
    builder.symbol(TRAP_HANDLER_NAME, flick_runtime_trap as *const u8);
    builder.symbol(
        FLOAT32_REMAINDER_NAME,
        flick_runtime_float32_remainder as *const u8,
    );
    builder.symbol(
        FLOAT64_REMAINDER_NAME,
        flick_runtime_float64_remainder as *const u8,
    );
    Ok(JITModule::new(builder))
}

fn encode_argument(argument: NativeValue, parameter_type: &IrType) -> Result<u64, ExecutionError> {
    let mismatch = || {
        ExecutionError::Setup(format!(
            "{argument:?} does not fit a parameter of type {parameter_type:?}"
        ))
    };
    match (argument, parameter_type) {
        (NativeValue::Boolean(value), IrType::Boolean) => Ok(u64::from(value)),
        (NativeValue::Integer(value), IrType::Integer(integer)) if integer.contains(value) => {
            // Битовый вид: отрицательные числа — в дополнительном коде.
            Ok(value as i64 as u64)
        }
        (NativeValue::Float(value), IrType::Float32 | IrType::Float64) => Ok(value.to_bits()),
        _ => Err(mismatch()),
    }
}

fn decode_result(bits: u64, return_type: &IrType) -> NativeValue {
    match return_type {
        IrType::Boolean => NativeValue::Boolean(bits != 0),
        IrType::Integer(integer) if integer.is_signed => {
            NativeValue::Integer(i128::from(bits as i64))
        }
        IrType::Integer(_) => NativeValue::Integer(i128::from(bits)),
        IrType::Float32 | IrType::Float64 => NativeValue::Float(f64::from_bits(bits)),
        _ => NativeValue::Unit,
    }
}

/// Единственный небезопасный вызов компилятора.
#[allow(unsafe_code)]
fn call_trampoline(address: *const u8, arguments: &[u64], result: &mut u64) {
    type Trampoline = extern "C" fn(*const u64, *mut u64);
    // SAFETY: `address` — начало переходника, созданного `define_entry_trampoline` с подписью
    // «два адреса, без результата» в соглашении о вызовах этого процессора, то есть ровно
    // `extern "C" fn(*const u64, *mut u64)`. Его модуль JIT принадлежит `CompiledProgram`,
    // который жив во время вызова, поэтому память кода не освобождена. Переходник читает
    // `arguments.len()` значений (столько параметров у функции — проверено в `run`) и пишет
    // не больше одного значения в `result`.
    let trampoline: Trampoline = unsafe { std::mem::transmute::<*const u8, Trampoline>(address) };
    trampoline(arguments.as_ptr(), result);
}
