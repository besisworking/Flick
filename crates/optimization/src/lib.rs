//! Оптимизации IR.
//!
//! Каждая оптимизация сохраняет смысл программы, включая остановки (`trap`): операция,
//! которая может остановить программу, не выбрасывается и не вычисляется заранее, если
//! она остановила бы программу.
//!
//! Порядок:
//! 1. **Переменные из памяти в значения** (`memory_to_registers`, «mem2reg»).
//! 2. **Лишние параметры блоков** — те, в которые всегда приходит одно и то же значение.
//! 3. **Свёртка констант**: `2 + 3` → `5`, `branch true` → `jump`.
//!    Тождества (`simplification`): `x + 0`, `2·x` → `x + x`, `x / 2ᵏ` → `x · 2⁻ᵏ`.
//!    Диапазоны целых (`value_ranges`): невозможное переполнение без проверки, известные
//!    сравнения — константы.
//! 4. **Повторные вычисления**: второе такое же вычисление берёт ответ первого.
//!    Повторные чтения памяти (`repeated_loads`) — тоже, если память между ними не могла
//!    измениться (это решают типы адресов).
//!    Неизменное в цикле (`loop_invariants`) считается один раз перед циклом.
//! 5. **Удаление неиспользуемых значений** (и параметров блоков, нужных только самим
//!    себе). Перед ним — поля составных значений без лишних копий (`aggregate_fields`):
//!    `field (make S {a, b}).1` → `b`.
//! 6. **Упрощение графа блоков**; одна запись в обеих ветвях — одна запись после них;
//!    ветвление, которое только выбирает значение, — `select`.
//! 7. **Поворот циклов**: условие цикла проверяется в конце, а не в начале
//!    (один переход на шаг цикла вместо двух); затем снова шаги 2–6.
//!    Доказанные обещания `maximum_iterations` не проверяются (`iteration_limits`).
//! 8. **Снятие доказанных проверок границ** (`bounds_checks`): `values[place]` под
//!    условием `place < values.count`.
//! 9. **Порядок команд для регистров**: сравнение, по которому ветвится блок, — последней
//!    командой; аргумент обратного перехода цикла — ниже последнего чтения параметра,
//!    который он заменяет (`jump_arguments`: тогда он занимает регистр параметра без
//!    пересылки).
//!
//! Шаги 2–6 повторяются, пока что-то меняется (каждый открывает работу другим).
//!
//! На уровне модуля: сначала оптимизируется каждая функция, затем маленькие функции
//! без вызовов встраиваются в места вызова (`inlining`), и изменённые функции
//! оптимизируются снова — уже вместе со встроенным телом.
//! В конце значения перенумеровываются подряд.

mod aggregate_fields;
mod block_parameters;
mod bounds_checks;
mod branch_selects;
mod constant_folding;
mod dead_code;
mod field_accesses;
mod inlining;
mod iteration_limits;
mod jump_arguments;
mod loop_invariants;
mod loop_rotation;
mod memory_to_registers;
mod region_usage;
mod repeated_computations;
mod repeated_loads;
mod simplification;
mod struct_parameters;
#[cfg(test)]
mod tests;
mod value_ranges;

use intermediate_representation::{Function, FunctionId, Module, simplify_control_flow};

pub use aggregate_fields::simplify_aggregate_fields;
pub use block_parameters::remove_redundant_block_parameters;
pub use bounds_checks::remove_proven_bounds_checks;
pub use branch_selects::convert_branches_to_selects;
pub use constant_folding::fold_constants;
pub use dead_code::remove_dead_code;
pub use inlining::inline_small_functions;
pub use jump_arguments::place_jump_arguments;
pub use loop_invariants::hoist_loop_invariants;
pub use loop_rotation::rotate_loops;
pub use memory_to_registers::promote_memory_to_registers;
pub use region_usage::{RegionReport, RegionUsage, UnknownReason, region_reports};
pub use repeated_computations::remove_repeated_computations;
pub use repeated_loads::{TypeTable, remove_repeated_loads};

/// Наибольшее число повторов шагов 2–6: обычно хватает двух-трёх.
const MAXIMUM_ROUNDS: usize = 8;

/// Сколько кругов встраивания: функция, в которую всё встроили, на следующем круге сама
/// может встроиться в своих вызывающих.
const INLINING_ROUNDS: usize = 3;

/// Оптимизирует все функции модуля.
pub fn optimize_module(module: &mut Module) {
    let everything = vec![true; module.functions.len()];
    optimize_needed(module, &everything);
}

/// Оптимизирует каждую функцию отдельно, без встраивания: вызовы остаются вызовами (так
/// `flick memory` показывает строку своей программы, а не строку внутри библиотеки).
pub fn optimize_module_without_inlining(module: &mut Module) {
    let everything: Vec<usize> = (0..module.functions.len()).collect();
    optimize_in_parallel(module, &everything);
}

/// Оптимизирует только функции, нужные программе, которая начинается с `roots` (точка
/// входа, проверки, ядра): остальная библиотека не исполняется, и время на неё не
/// тратится. Ненужные функции остаются как были.
pub fn optimize_module_from(module: &mut Module, roots: &[FunctionId]) {
    let needed = module.reachable_from(roots);
    optimize_needed(module, &needed);
}

fn optimize_needed(module: &mut Module, needed: &[bool]) {
    let chosen: Vec<usize> = (0..module.functions.len())
        .filter(|&index| needed[index])
        .collect();
    optimize_in_parallel(module, &chosen);
    // `FLICK_PROFILE` (профиль интерпретатора по функциям): без встраивания, иначе всё
    // время досталось бы функции, в которую встроено.
    let rounds = if std::env::var_os("FLICK_PROFILE").is_some() {
        0
    } else {
        INLINING_ROUNDS
    };
    for _ in 0..rounds {
        let changed = inline_small_functions(module, needed);
        if changed.is_empty() {
            break;
        }
        let changed: Vec<usize> = changed.into_iter().map(|function| function.0).collect();
        optimize_in_parallel(module, &changed);
    }
}

/// Оптимизирует названные функции на всех ядрах: каждая функция оптимизируется сама по
/// себе (общие только описания типов, их никто не меняет). Поток берёт следующую
/// функцию, когда закончил свою, — большие и маленькие функции так делятся ровно.
fn optimize_in_parallel(module: &mut Module, indices: &[usize]) {
    let quiet = loop_invariants::quiet_functions(&module.functions);
    let Module {
        functions,
        structs,
        enums,
        ..
    } = module;
    let types = TypeTable {
        structs,
        enums,
        quiet_functions: &quiet,
    };
    let mut wanted = vec![false; functions.len()];
    for index in indices {
        wanted[*index] = true;
    }
    let chosen: Vec<&mut Function> = functions
        .iter_mut()
        .zip(&wanted)
        .filter_map(|(function, is_wanted)| is_wanted.then_some(function))
        .collect();
    let thread_count = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(chosen.len());
    if thread_count <= 1 {
        for function in chosen {
            optimize_function_with_types(function, types);
        }
    } else {
        let queue = std::sync::Mutex::new(chosen.into_iter());
        std::thread::scope(|scope| {
            for _ in 0..thread_count {
                scope.spawn(|| {
                    loop {
                        // Замок держится только на время взятия следующей функции.
                        let next = queue.lock().map_or(None, |mut queue| queue.next());
                        let Some(function) = next else { break };
                        optimize_function_with_types(function, types);
                    }
                });
            }
        });
    }
    for index in indices {
        check_in_debug_builds(module, *index);
    }
}

/// В отладочной сборке (и в тестах) IR проверяется после каждой оптимизированной функции —
/// только она сама (проверка всего модуля после каждой функции росла бы как квадрат размера
/// программы):
/// ошибка оптимизации, которую следующие шаги случайно «починили» бы в неверную, но
/// правильно устроенную программу, видна сразу и с именем функции.
fn check_in_debug_builds(module: &Module, index: usize) {
    if cfg!(debug_assertions) {
        let errors = intermediate_representation::verify_function(module, index);
        let name = &module.functions[index].name;
        assert!(
            errors.is_empty(),
            "an optimization of `{name}` produced malformed IR: {errors:?}"
        );
    }
}

/// Оптимизирует функцию без составных типов (для проверок отдельных функций).
pub fn optimize_function(function: &mut Function) {
    optimize_function_with_types(
        function,
        TypeTable {
            structs: &[],
            enums: &[],
            quiet_functions: &[],
        },
    );
}

pub fn optimize_function_with_types(function: &mut Function, types: TypeTable) {
    if function.blocks.is_empty() {
        return;
    }
    // Оптимизации переставляют блоки как удобно: структура для видеокарты описывает код
    // до них (генератор SPIR-V берёт неоптимизированный IR).
    function.constructs.clear();
    simplify_control_flow(function);
    field_accesses::split_field_accesses(function, types.structs);
    promote_memory_to_registers(function);
    simplify_repeatedly(function, types);
    // Поворот циклов — после остальных оптимизаций: так начала циклов уже короткие.
    if rotate_loops(function) {
        simplify_control_flow(function);
        simplify_repeatedly(function, types);
    }
    // Лишние проверки `maximum_iterations`: сравнение становится `false`, остальное
    // (счётчик, остановку) убирают обычные шаги.
    if iteration_limits::remove_proven_iteration_limits(function) {
        simplify_control_flow(function);
        simplify_repeatedly(function, types);
    }
    // Адрес без проверки ничего не делает сам: неиспользуемые такие адреса убираются.
    if remove_proven_bounds_checks(function) {
        remove_repeated_computations(function);
        remove_dead_code(function);
        // Адреса без проверок одинаковы в обеих ветвях: запись — после ветвления.
        if branch_selects::merge_stores_of_both_arms(function) {
            convert_branches_to_selects(function);
            simplify_control_flow(function);
            remove_dead_code(function);
        }
    }
    if simplification::place_branch_conditions(function) {
        remove_dead_code(function);
    }
    jump_arguments::place_jump_arguments(function);
    function.renumber_values();
}

/// Шаги 2–6, пока что-то меняется.
fn simplify_repeatedly(function: &mut Function, types: TypeTable) {
    for _ in 0..MAXIMUM_ROUNDS {
        let mut is_changed = remove_redundant_block_parameters(function);
        is_changed |= fold_constants(function);
        is_changed |= simplification::simplify_instructions(function);
        is_changed |= value_ranges::use_value_ranges(function);
        is_changed |= simplification::propagate_branch_conditions(function);
        is_changed |= simplify_aggregate_fields(function);
        is_changed |= struct_parameters::split_struct_parameters(function, types.structs);
        is_changed |= remove_repeated_loads(function, types);
        is_changed |= remove_repeated_computations(function);
        is_changed |= hoist_loop_invariants(function, types);
        is_changed |= remove_dead_code(function);
        // Сначала прямые переходы для `a && b`, затем выбор: иначе условие цикла стало бы
        // выбором, и под ним ничего не было бы известно.
        is_changed |= simplification::thread_jumps(function);
        is_changed |= branch_selects::merge_stores_of_both_arms(function);
        is_changed |= convert_branches_to_selects(function);
        let block_count = function.blocks.len();
        simplify_control_flow(function);
        is_changed |= function.blocks.len() != block_count;
        if !is_changed {
            break;
        }
    }
}
