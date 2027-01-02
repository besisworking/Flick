//! Перевод проверенной программы в IR (`intermediate_representation`).
//!
//! Работает после всех проверок и рассчитывает, что ошибок в программе нет.
//!
//! - **Обобщения разворачиваются.** Для каждого набора типов создаётся своя копия функции
//!   (`Max<float32>`), структуры и перечисления (`Option<int32>`). Копии создаются по мере
//!   того, как встречаются вызовы: сначала переводятся все необобщённые функции.
//! - **`distinct`-типы и псевдонимы исчезают:** `Nanoseconds` становится `u64`.
//! - **Изменяемое живёт в памяти.** Переменные `var` и `mutable`, параметры `owned` получают
//!   место в памяти функции (`stack_slot`). Параметр `exclusive` и `exclusive this`
//!   передаются указателем: изменения видит вызывающий. Остальное — значения SSA.
//! - **Константы считает компилятор** (`constants.rs`): выражение константы выполняется
//!   интерпретатором один раз, а в код подставляется готовое значение.
//! - **После перевода граф блоков упрощается** (`simplify_module`): пустые и недостижимые
//!   блоки убираются, цепочки склеиваются.

mod cleanup;
mod columns;
mod constants;
mod drawing;
mod dynamic;
mod expressions;
mod gpu;
mod gpu_chunks;
mod group;
mod hardware;
mod lowerer;
mod patterns;
mod print;
mod registers;
mod screen;
mod split;
mod statements;
mod structured;
#[cfg(test)]
mod tests;
mod texture;

use diagnostics::Diagnostic;
use intermediate_representation::Module;
use name_resolution::{ProgramFile, ResolvedProgram};
use type_checking::TypedProgram;

/// Результат перевода: модуль IR и сообщения о том, что IR пока не умеет.
#[derive(Debug)]
pub struct LoweredProgram {
    pub module: Module,
    /// Функции констант (уже вычисленных): их вызовы заменены значениями.
    pub constants: Vec<ConstantFunction>,
    /// Проверки (`test Name { ... }`) в порядке объявления: их запускает `flick test`.
    pub tests: Vec<intermediate_representation::FunctionId>,
    /// Проверки, которые должны остановить программу (`test Name stops`).
    pub tests_that_stop: Vec<intermediate_representation::FunctionId>,
    /// Замеры (`benchmark`) в порядке объявления.
    pub benchmarks: Vec<intermediate_representation::FunctionId>,
    /// Ядра видеокарты: функция и размер группы потоков (недостающие измерения — 1).
    pub kernels: Vec<(intermediate_representation::FunctionId, [u32; 3])>,
    /// Шейдеры видеокарты: функция, вид и есть ли у вершинного данные копий
    /// (`vertex(instance: …)`).
    pub shaders: Vec<(
        intermediate_representation::FunctionId,
        intermediate_representation::ShaderStage,
        bool,
    )>,
    /// Настройки рисования пиксельных шейдеров (`fragment(blend: alpha, faces: front)`) —
    /// часть конвейера Vulkan.
    pub fragment_settings: Vec<(
        intermediate_representation::FunctionId,
        syntax_tree::Blending,
        syntax_tree::Faces,
    )>,
    /// Ядра, которые делят значения с группой: для генератора SPIR-V.
    pub group_kernels: Vec<GroupKernel>,
    pub diagnostics: Vec<Vec<Diagnostic>>,
}

pub use intermediate_representation::GroupKernel;

/// Переводит программу в IR. Вызывать только для программы без ошибок.
pub fn lower_program(
    files: &[ProgramFile],
    program: &ResolvedProgram,
    typed: &TypedProgram,
) -> LoweredProgram {
    let mut lowerer = lowerer::Lowerer::new(files, program, typed);
    lowerer.collect_declarations();
    lowerer.lower_all();
    let mut lowered = lowerer.finish();
    lowered.module.source_files = files
        .iter()
        .map(|file| {
            intermediate_representation::SourceIndex::new(
                file.source_file.name().to_string(),
                file.source_file.text(),
            )
        })
        .collect();
    intermediate_representation::simplify_module(&mut lowered.module);
    if lowered.diagnostics.iter().all(Vec::is_empty) {
        constants::evaluate_constants(&mut lowered);
    }
    lowered
}

/// Функция IR, которая вычисляет константу.
#[derive(Debug, Clone)]
pub struct ConstantFunction {
    pub function: intermediate_representation::FunctionId,
    pub file: source_files::FileId,
    /// Имя константы в объявлении: сюда указывает ошибка вычисления.
    pub span: source_files::Span,
    pub name: String,
}
