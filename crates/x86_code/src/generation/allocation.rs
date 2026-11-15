//! Раскладка значений по регистрам: живость по блокам и линейное сканирование.
//!
//! Значения целых, `boolean`, адресов и составных (в регистре — адрес содержимого)
//! получают регистры `rbx`, `r12`–`r15` (живут и через вызовы) и `r8`–`r10` (только между
//! вызовами); дробные и векторы — `xmm4`–`xmm15` (между вызовами). Это регистры,
//! которые сохраняют обе системы (System V и Windows) — значит, их сохраняют и функции
//! среды выполнения; свои функции сохраняют те из них, которые используют. Поэтому значение
//! в регистре переживает любой вызов. Рабочие регистры команд `rsi`, `rdi` и `r11` тоже
//! держат значения — там, где их не пишет код ни одного места на отрезках значения
//! (`clobbers`): так у простого кода между вызовами 11 регистров. `rax`, `rcx` и `rdx` —
//! только рабочие и никогда не держат значения между командами.
//!
//! Время жизни значения — отрезки номеров команд по блокам, где оно живо (от входа в блок
//! или определения до выхода или последнего чтения), с «дырами» между ними. Два значения
//! делят регистр, если их отрезки не пересекаются: ни одно не живо там, где пишется
//! другое. Так счётчик цикла `count + 1` занимает регистр `count`, хотя `count` ещё нужен
//! на выходе из цикла по другой ветви (`add rbx, 1` вместо трёх пересылок). Если регистров
//! не хватает, в памяти остаётся значение с самой редкой работой на длину жизни. Результат
//! берёт, если можно, регистр операнда, который на нём кончается (`add r, x` без `mov`), или
//! регистр, где его ждёт параметр блока (переход тогда ничего не пересылает).
//!
//! Значение, которое живёт через цикл, но внутри не нужно, там, где регистров не хватает,
//! получает «дыру» на блоках цикла (`loop_holes`): внутри цикла его регистр берут другие,
//! а само оно перед входом пишется в ячейку и на выходах читается обратно.
//!
//! Значение, которое живёт через вызовы, может взять и регистр, который вызов меняет
//! (`r8`–`r10`, `xmm4`–`xmm15`): тогда перед каждым таким вызовом оно сохраняется в свою
//! ячейку, а после — читается обратно (`preserved`). Так бывает, только если значение
//! используется чаще, чем стоят эти сохранения (с весом циклов), и не читается самими
//! этими вызовами (команда с вызовом внутри могла бы прочитать регистр уже после вызова).

use intermediate_representation::{
    BinaryOperator, Comparison, ConversionMode, Function, IrType, Operation, Terminator, ValueId,
};

use super::ValueClass;
use super::clobbers::{ALL_SCRATCH, SCRATCH_ALLOCATABLE};
use crate::encoding::{Register, VectorRegister};

/// Регистры для значений — те, что сохраняют все.
pub(super) const ALLOCATABLE: [Register; 5] = [
    Register::Rbx,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];

/// Регистры для значений, которые не живут через вызов: вызов (среды или свой) может их
/// поменять. Команды их как рабочие не используют.
pub(super) const CALL_CLOBBERED: [Register; 3] = [Register::R8, Register::R9, Register::R10];

/// Регистры SIMD для дробных значений. `xmm0`–`xmm3` — рабочие у команд.
pub(super) const VECTOR_ALLOCATABLE: [VectorRegister; 12] = [
    VectorRegister(4),
    VectorRegister(5),
    VectorRegister(6),
    VectorRegister(7),
    VectorRegister(8),
    VectorRegister(9),
    VectorRegister(10),
    VectorRegister(11),
    VectorRegister(12),
    VectorRegister(13),
    VectorRegister(14),
    VectorRegister(15),
];

/// Раскладка: регистр общего назначения или SIMD каждого значения (`None` — в ячейке).
pub(super) struct Allocation {
    pub(super) registers: Vec<Option<Register>>,
    pub(super) vector_registers: Vec<Option<VectorRegister>>,
    /// Для команды с вызовом (блок, номер команды) — значения в меняемых вызовом
    /// регистрах, которые живут через неё: сохранить до, прочитать после.
    pub(super) preserved: std::collections::HashMap<(usize, usize), Vec<ValueId>>,
    /// Значения из памяти с регистром на время цикла (`loop_registers`).
    pub(super) loop_registers: Vec<super::loop_registers::LoopRegister>,
    /// Дыры в циклах (`loop_holes`): по блоку — значения, которые перед его переходом
    /// пишутся в ячейку; по переходу (откуда, куда) — которые на нём читаются из ячейки.
    pub(super) hole_stores: Vec<Vec<ValueId>>,
    pub(super) hole_reloads: std::collections::HashMap<(usize, usize), Vec<ValueId>>,
    /// Живые на входе каждого блока (биты по номерам значений).
    pub(super) live_in: Vec<Vec<u64>>,
}

/// Раскладывает значения по регистрам. Значения из `excluded` (константы, слитые
/// сравнения) регистра не получают. Дробные получают регистр SIMD, только если не живут
/// через вызов: функции среды (System V) и свои функции меняют все регистры SIMD.
/// `clobbers` — рабочие регистры, которые пишет код каждого места (`clobbers`): значение
/// получает рабочий регистр, только если ни одно место на его отрезках его не пишет.
/// `extra_operands` — что команда (блок, номер) читает сверх своих операндов (массив и
/// номер слитого с ней адреса элемента).
pub(super) fn allocate_registers(
    function: &Function,
    classes: &[ValueClass],
    excluded: &[bool],
    clobbers: &[u8],
    extra_operands: &std::collections::HashMap<(usize, usize), Vec<ValueId>>,
) -> Allocation {
    let value_count = classes.len();
    let (intervals, mut ranges, calls, live_in) =
        live_intervals(function, classes, value_count, extra_operands);
    // Дыры в циклах, где регистров не хватает (`loop_holes`).
    let is_general = |class: ValueClass| {
        matches!(
            class,
            ValueClass::Integer(_)
                | ValueClass::Boolean
                | ValueClass::Address
                | ValueClass::Composite
        )
    };
    let hole_candidates: Vec<bool> = (0..value_count)
        .map(|value| is_general(classes[value]) && !excluded[value])
        .collect();
    let holes = super::loop_holes::punch_holes(
        function,
        &hole_candidates,
        &mut ranges,
        &live_in,
        ALLOCATABLE.len() + CALL_CLOBBERED.len() + SCRATCH_ALLOCATABLE.len(),
    );
    let mut scratch_permitted = scratch_permissions(&ranges, clobbers);
    forbid_clobbered_write_sites(function, clobbers, &mut scratch_permitted);
    let preservable = preservable_values(function, classes, &ranges, &calls);
    // Вызовы, которые читают все свои аргументы до перехода и без раскладки по регистрам
    // среды: свои функции (аргументы — в стек) и `keep`.
    let places = instruction_places(function);
    let reads_before_call: Vec<usize> = calls
        .iter()
        .copied()
        .filter(|call| {
            places.get(call).is_some_and(|(block, number)| {
                matches!(
                    function.blocks[*block].instructions[*number].operation,
                    Operation::Call { .. }
                        | Operation::CallIndirect { .. }
                        | Operation::KeepValue { .. }
                )
            })
        })
        .collect();
    let registers = allocate_class(
        &intervals,
        &ranges,
        classes,
        excluded,
        function,
        &ALLOCATABLE,
        &CALL_CLOBBERED,
        (&SCRATCH_ALLOCATABLE, &scratch_permitted),
        |class| {
            matches!(
                class,
                ValueClass::Integer(_)
                    | ValueClass::Boolean
                    | ValueClass::Address
                    | ValueClass::Composite
            )
        },
        &calls,
        &preservable,
        &reads_before_call,
    );
    let vector_registers = allocate_class(
        &intervals,
        &ranges,
        classes,
        excluded,
        function,
        &[],
        &VECTOR_ALLOCATABLE,
        (&[], &[]),
        |class| {
            matches!(
                class,
                ValueClass::Float32 | ValueClass::Float64 | ValueClass::Vector(_)
            )
        },
        &calls,
        &preservable,
        &reads_before_call,
    );
    // Где что сохранять: по командам с вызовом внутри отрезка значения.
    let mut preserved: std::collections::HashMap<(usize, usize), Vec<ValueId>> =
        std::collections::HashMap::new();
    for (value, value_ranges) in ranges.iter().enumerate() {
        let in_clobbered = registers[value]
            .is_some_and(|register| CALL_CLOBBERED.contains(&register))
            || vector_registers[value].is_some();
        if !in_clobbered {
            continue;
        }
        // Только вызовы, через которые значение живо (не те, что в его «дырах»: там регистр
        // может держать другое значение).
        for call in calls
            .iter()
            .filter(|call| lives_across(value_ranges, **call))
        {
            if let Some(place) = places.get(call) {
                preserved.entry(*place).or_default().push(ValueId(value));
            }
        }
    }
    let mut unsuitable = excluded.to_vec();
    // Дробная константа может жить в регистре на время цикла: иначе её первое место в
    // сравнении (`vucomiss` берёт его из регистра) читается из таблицы на каждом шаге.
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        if let Operation::Constant(intermediate_representation::Constant::Float(_)) =
            instruction.operation
        {
            unsuitable[instruction.result.0] = false;
        }
    }
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        if let Operation::GpuRun { arguments, .. } | Operation::GpuDraw { arguments, .. } =
            &instruction.operation
        {
            for argument in arguments {
                unsuitable[argument.0] = true;
            }
        }
    }
    let loop_registers =
        super::loop_registers::assign_loop_registers(&super::loop_registers::Inputs {
            function,
            classes,
            unsuitable: &unsuitable,
            registers: &registers,
            vector_registers: &vector_registers,
            intervals: &intervals,
            ranges: &ranges,
            calls: &calls,
            clobbers,
        });
    let (hole_stores, hole_reloads) = needed_holes(
        function,
        &holes,
        &registers,
        &ranges,
        clobbers,
        &calls,
        &loop_registers,
    );
    Allocation {
        registers,
        vector_registers,
        preserved,
        loop_registers,
        live_in,
        hole_stores,
        hole_reloads,
    }
}

/// Записи и чтения дыр, которые нужны: у значения есть регистр, и внутри цикла его
/// занимает другое значение (в том числе на время внутреннего цикла, `loop_registers`),
/// пишет код какого-то места или меняет вызов. Иначе регистр держит значение через весь
/// цикл и так.
#[allow(clippy::type_complexity)]
fn needed_holes(
    function: &Function,
    holes: &[super::loop_holes::Hole],
    registers: &[Option<Register>],
    ranges: &[Vec<(usize, usize)>],
    clobbers: &[u8],
    calls: &[usize],
    loop_registers: &[super::loop_registers::LoopRegister],
) -> (
    Vec<Vec<ValueId>>,
    std::collections::HashMap<(usize, usize), Vec<ValueId>>,
) {
    let mut stores = vec![Vec::new(); function.blocks.len()];
    let mut reloads: std::collections::HashMap<(usize, usize), Vec<ValueId>> =
        std::collections::HashMap::new();
    if holes.is_empty() {
        return (stores, reloads);
    }
    let mut starts = Vec::with_capacity(function.blocks.len());
    let mut position = 0;
    for block in &function.blocks {
        starts.push(position);
        position += 2 + block.instructions.len();
    }
    let block_places = |block: usize| {
        (
            starts[block],
            starts[block] + 1 + function.blocks[block].instructions.len(),
        )
    };
    for hole in holes {
        let Some(register) = registers[hole.value.0] else {
            continue;
        };
        let places: Vec<(usize, usize)> = hole
            .blocks
            .iter()
            .map(|block| block_places(*block))
            .collect();
        let inside = |position: usize| {
            places
                .iter()
                .any(|(start, end)| *start <= position && position <= *end)
        };
        let scratch = super::clobbers::scratch_bit(register);
        let is_taken = registers.iter().enumerate().any(|(other, other_register)| {
            other != hole.value.0
                && *other_register == Some(register)
                && ranges[other].iter().any(|(start, end)| {
                    places
                        .iter()
                        .any(|(place_start, place_end)| start <= place_end && place_start <= end)
                })
        });
        let is_written = scratch != 0
            && places.iter().any(|(start, end)| {
                clobbers[*start..=*end]
                    .iter()
                    .any(|clobber| clobber & scratch != 0)
            });
        let is_called =
            CALL_CLOBBERED.contains(&register) && calls.iter().any(|call| inside(*call));
        // Регистр на время цикла внутри дыры (от перехода в цикл до его конца).
        let is_lent = loop_registers.iter().any(|loop_register| {
            let held = match loop_register.place {
                super::loop_registers::LoopPlace::General(held)
                | super::loop_registers::LoopPlace::ArrayData(held) => held,
                super::loop_registers::LoopPlace::Vector(_) => return false,
            };
            let first = loop_register
                .entries
                .iter()
                .map(|entry| block_places(*entry).1)
                .min()
                .unwrap_or(block_places(loop_register.first_block).0);
            let last = block_places(loop_register.last_block).1;
            held == register
                && places
                    .iter()
                    .any(|(start, end)| *start <= last && first <= *end)
        });
        if !(is_taken || is_written || is_called || is_lent) {
            continue;
        }
        for entry in &hole.entries {
            if !stores[*entry].contains(&hole.value) {
                stores[*entry].push(hole.value);
            }
        }
        for exit in &hole.exits {
            let list = reloads.entry(*exit).or_default();
            if !list.contains(&hole.value) {
                list.push(hole.value);
            }
        }
    }
    (stores, reloads)
}

/// Параметр блока пишут пересылки перехода в блок — на месте перехода, вне отрезков
/// параметра; пересылки обратного перехода цикла (блок только с переходом) могут стоять и
/// на месте ветвления перед ним, до сравнения. Код этих мест после пересылок не должен
/// менять регистр параметра: параметр не берёт рабочие регистры, которые там пишутся.
fn forbid_clobbered_write_sites(function: &Function, clobbers: &[u8], permitted: &mut [u8]) {
    let mut terminators = Vec::with_capacity(function.blocks.len());
    let mut position = 0;
    for block in &function.blocks {
        terminators.push(position + 1 + block.instructions.len());
        position += 2 + block.instructions.len();
    }
    let predecessors = function.predecessors();
    for (index, block) in function.blocks.iter().enumerate() {
        let mut written = clobbers[terminators[index]];
        if block.instructions.is_empty() && block.parameters.is_empty() {
            for predecessor in &predecessors[index] {
                written |= clobbers[terminators[predecessor.0]];
            }
        }
        if written == 0 {
            continue;
        }
        for target in block.terminator.targets() {
            for parameter in &function.blocks[target.0].parameters {
                permitted[parameter.0] &= !written;
            }
        }
    }
}

/// Какие рабочие регистры может держать каждое значение (биты по `SCRATCH_ALLOCATABLE`):
/// те, что не пишет ни одно место на его отрезках (включая концы: там значение пишется или
/// читается).
fn scratch_permissions(ranges: &[Vec<(usize, usize)>], clobbers: &[u8]) -> Vec<u8> {
    // Сколько мест до каждого номера пишут каждый рабочий регистр.
    let mut before = vec![[0u32; SCRATCH_ALLOCATABLE.len()]; clobbers.len() + 1];
    for (position, mask) in clobbers.iter().enumerate() {
        let mut counts = before[position];
        for (bit, count) in counts.iter_mut().enumerate() {
            *count += u32::from((mask >> bit) & 1);
        }
        before[position + 1] = counts;
    }
    ranges
        .iter()
        .map(|value_ranges| {
            let mut permitted = ALL_SCRATCH;
            for (start, end) in value_ranges {
                let end = (*end).min(clobbers.len().saturating_sub(1));
                if *start > end {
                    continue;
                }
                let (first, last) = (before[*start], before[end + 1]);
                for (bit, (low, high)) in first.iter().zip(&last).enumerate() {
                    if high > low {
                        permitted &= !(1 << bit);
                    }
                }
            }
            permitted
        })
        .collect()
}

/// Номер каждой команды в порядке `live_intervals` → (блок, номер команды в блоке).
fn instruction_places(function: &Function) -> std::collections::HashMap<usize, (usize, usize)> {
    let mut places = std::collections::HashMap::new();
    let mut position = 0;
    for (index, block) in function.blocks.iter().enumerate() {
        for number in 0..block.instructions.len() {
            places.insert(position + 1 + number, (index, number));
        }
        position += 2 + block.instructions.len();
    }
    places
}

/// Может ли значение, живущее через вызовы, держаться в меняемом вызовом регистре: ни
/// один вызов в его отрезке его не читает, и использований (с весом циклов) больше, чем
/// стоят сохранение и чтение у каждого вызова.
fn preservable_values(
    function: &Function,
    classes: &[ValueClass],
    ranges: &[Vec<(usize, usize)>],
    calls: &[usize],
) -> Vec<bool> {
    let value_count = classes.len();
    let weights = use_weights(function, value_count);
    let depth = loop_depths(function);
    let places = instruction_places(function);
    // Вес каждого вызова и кого он читает.
    let mut call_weight = std::collections::HashMap::new();
    let mut read_by_call = vec![false; value_count];
    for call in calls {
        let Some((block, number)) = places.get(call) else {
            continue;
        };
        call_weight.insert(*call, 8u64.saturating_pow(depth[*block].min(6)));
        for operand in function.blocks[*block].instructions[*number]
            .operation
            .operands()
        {
            read_by_call[operand.0] = true;
        }
    }
    (0..value_count)
        .map(|value| {
            let crossed: Vec<usize> = calls
                .iter()
                .copied()
                .filter(|call| {
                    ranges[value]
                        .iter()
                        .any(|(start, end)| start < call && call <= end)
                })
                .collect();
            if crossed.is_empty() {
                return false;
            }
            // Читает ли его какой-то вызов из отрезка (грубо: любой вызов функции).
            if read_by_call[value]
                && crossed.iter().any(|call| {
                    places.get(call).is_some_and(|(block, number)| {
                        function.blocks[*block].instructions[*number]
                            .operation
                            .operands()
                            .contains(&ValueId(value))
                    })
                })
            {
                return false;
            }
            let cost: u64 = crossed
                .iter()
                .map(|call| call_weight.get(call).copied().unwrap_or(1))
                .fold(0u64, |sum, weight| {
                    sum.saturating_add(weight.saturating_mul(2))
                });
            weights[value] > cost
        })
        .collect()
}

/// Линейное сканирование одного вида регистров. Регистры `safe` переживают вызовы,
/// `clobbered` — нет: их получает только значение, отрезок которого не содержит вызова
/// (включая вызов, который читает значение последним: аргументы среды раскладываются по
/// регистрам по очереди и могли бы затереть друг друга). Таким значениям сначала даются
/// `clobbered`, чтобы `safe` оставались тем, что живёт через вызовы. Рабочие регистры
/// (`scratch`: регистры и маска разрешённых каждому значению) — раньше всех: их может
/// взять не всякое значение.
#[allow(clippy::too_many_arguments)]
fn allocate_class<R: Copy + PartialEq>(
    intervals: &[Option<(usize, usize)>],
    ranges: &[Vec<(usize, usize)>],
    classes: &[ValueClass],
    excluded: &[bool],
    function: &Function,
    safe: &[R],
    clobbered: &[R],
    scratch: (&[R], &[u8]),
    suits: impl Fn(ValueClass) -> bool,
    calls: &[usize],
    preservable: &[bool],
    reads_before_call: &[usize],
) -> Vec<Option<R>> {
    let value_count = classes.len();
    let mut registers = vec![None; value_count];
    let weights = use_weights(function, value_count);
    let sharable = sharable_operands(function, classes);
    let partners = jump_partners(function, classes);
    // Значения, которым нужна именно память: аргументы ядер и рисования передаются адресом
    // своей ячейки.
    let mut needs_memory = vec![false; value_count];
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        if let Operation::GpuRun { arguments, .. } | Operation::GpuDraw { arguments, .. } =
            &instruction.operation
        {
            for argument in arguments {
                needs_memory[argument.0] = true;
            }
        }
    }
    // (начало, конец, значение, живёт ли через вызов)
    let mut candidates: Vec<(usize, usize, usize, bool)> = intervals
        .iter()
        .enumerate()
        .filter_map(|(value, interval)| {
            let (start, end) = (*interval)?;
            // Вызов, который значение читает последним, — не помеха, если вызов читает
            // аргументы до самого вызова и не раскладывает их по регистрам по очереди
            // (свои функции и `keep`).
            let crosses_call = calls.iter().any(|call| {
                ranges[value].iter().any(|(range_start, range_end)| {
                    range_start < call
                        && (call < range_end
                            || (call == range_end && !reads_before_call.contains(call)))
                })
            });
            let suitable = suits(classes[value]) && !needs_memory[value] && !excluded[value];
            let possible = !crosses_call || !safe.is_empty() || preservable[value];
            (suitable && possible).then_some((start, end, value, crosses_call))
        })
        .collect();
    candidates.sort_unstable_by_key(|(start, end, value, _)| (*start, *end, *value));
    // Занятые сейчас: (конец, значение, регистр). Регистр могут держать несколько значений,
    // если их отрезки не пересекаются.
    let mut active: Vec<(usize, usize, R)> = Vec::new();
    for (start, end, value, crosses_call) in candidates {
        // Кончившиеся раньше начала этого ни с чем больше не пересекутся.
        active.retain(|(active_end, _, _)| *active_end >= start);
        let dying = &sharable[value];
        // Мешает ли занявший регистр: их отрезки пересекаются. Операнд, который кончается
        // на этой команде и который команда читает до записи результата, не мешает:
        // результат может занять его регистр.
        let interferes = |other: usize| {
            let shared = (dying.contains(&other) && !crosses_call).then_some(start);
            overlaps(&ranges[other], &ranges[value], shared)
        };
        let available = |register: &R| {
            active
                .iter()
                .all(|(_, other, held)| held != register || !interferes(*other))
        };
        let (scratch_registers, scratch_permitted) = scratch;
        let allowed = |register: &R| match scratch_registers
            .iter()
            .position(|scratch_register| scratch_register == register)
        {
            Some(place) => scratch_permitted[value] & (1 << place) != 0,
            None => {
                !crosses_call
                    || safe.contains(register)
                    || (preservable[value] && clobbered.contains(register))
            }
        };
        // Сначала — регистр, где значение ждёт (или откуда приходит) параметр перехода,
        // потом — регистр кончившегося операнда.
        let preferred = partners[value]
            .iter()
            .chain(dying)
            .filter_map(|other| registers[*other])
            .find(|register| available(register) && allowed(register));
        if let Some(register) = preferred {
            registers[value] = Some(register);
            active.push((end, value, register));
            continue;
        }
        // Свободный разрешённый: живущему через вызов — сначала сохраняемые всеми (их
        // не нужно сохранять у вызовов), иначе — сначала меняемые вызовом.
        let order: Vec<R> = if crosses_call {
            safe.iter().chain(clobbered).copied().collect()
        } else {
            scratch_registers
                .iter()
                .chain(clobbered)
                .chain(safe)
                .copied()
                .collect()
        };
        let choice = order
            .into_iter()
            .find(|register| allowed(register) && available(register));
        if let Some(register) = choice {
            registers[value] = Some(register);
            active.push((end, value, register));
            continue;
        }
        // Свободных нет: в памяти остаётся самое «лёгкое» значение — с наименьшей
        // плотностью использований (вес использований на длину жизни; в цикле
        // использование весит больше): долгоживущее значение с редкими использованиями
        // дешевле держать в памяти, чем короткое промежуточное. Выбор — из занимающих
        // разрешённый регистр, где мешает только оно одно.
        let density = |value: usize, interval_start: usize, interval_end: usize| {
            let length = (interval_end - interval_start + 1) as u128;
            u128::from(weights[value]) * 1024 / length
        };
        let density_of = |other: usize| {
            let (other_start, other_end) = intervals[other].unwrap_or((0, 0));
            density(other, other_start, other_end)
        };
        let lightest = active
            .iter()
            .enumerate()
            .filter(|(_, (_, other, register))| {
                allowed(register)
                    && interferes(*other)
                    && active.iter().all(|(_, another, held)| {
                        held != register || another == other || !interferes(*another)
                    })
            })
            .min_by_key(|(_, (_, other, _))| density_of(*other))
            .map(|(position, _)| position);
        if let Some(lightest) = lightest
            && density_of(active[lightest].1) < density(value, start, end)
        {
            let (_, spilled, register) = active.swap_remove(lightest);
            registers[spilled] = None;
            registers[value] = Some(register);
            active.push((end, value, register));
        }
    }
    registers
}

/// Пересекаются ли отрезки двух значений (отсортированные, без общих точек внутри
/// списка). Точка `shared`, где отрезок первого кончается, а второго начинается (операнд,
/// который здесь последний раз читается, и результат той же команды), — не пересечение.
fn overlaps(first: &[(usize, usize)], second: &[(usize, usize)], shared: Option<usize>) -> bool {
    let (mut left, mut right) = (0, 0);
    while left < first.len() && right < second.len() {
        let (first_start, first_end) = first[left];
        let (second_start, second_end) = second[right];
        let low = first_start.max(second_start);
        let high = first_end.min(second_end);
        let is_handover = Some(low) == shared && first_end == low && second_start == low;
        if low <= high && !is_handover {
            return true;
        }
        if first_end < second_end {
            left += 1;
        } else {
            right += 1;
        }
    }
    false
}

/// Живо ли значение через команду `at` (до неё и после неё).
fn lives_across(ranges: &[(usize, usize)], at: usize) -> bool {
    ranges.iter().any(|(start, end)| *start < at && at < *end)
}

/// Операнды, чей регистр может занять результат, если операнд на этой команде кончается:
/// источник копии (целое в целое без проверки, смена типа указателя), указатель адреса
/// поля (`lea` читает его до записи) и операнды целого
/// действия — левое (команда кладёт его в регистр результата первым) и правое у
/// перестановочного (генератор тогда меняет их местами). Остальное команда читает до записи
/// результата.
fn sharable_operands(function: &Function, classes: &[ValueClass]) -> Vec<Vec<usize>> {
    let mut sharable = vec![Vec::new(); classes.len()];
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        let operands = match &instruction.operation {
            Operation::Convert {
                value,
                mode: ConversionMode::Exact | ConversionMode::Wrapping,
            } if matches!(
                classes[value.0],
                ValueClass::Integer(_) | ValueClass::Boolean
            ) && matches!(classes[instruction.result.0], ValueClass::Integer(_)) =>
            {
                vec![value.0]
            }
            Operation::PointerCast { pointer } | Operation::FieldAddress { pointer, .. } => {
                vec![pointer.0]
            }
            Operation::Binary {
                operator,
                left,
                right,
                ..
            } if matches!(
                classes[left.0],
                ValueClass::Integer(_) | ValueClass::Boolean
            ) =>
            {
                if is_commutative(*operator) {
                    vec![left.0, right.0]
                } else {
                    vec![left.0]
                }
            }
            // Дробное действие — одна команда AVX с тремя операндами: оба читаются до
            // записи результата. Так сумма цикла остаётся в регистре своего параметра.
            Operation::Binary {
                operator:
                    BinaryOperator::Add
                    | BinaryOperator::Subtract
                    | BinaryOperator::Multiply
                    | BinaryOperator::Divide,
                left,
                right,
                ..
            } if matches!(classes[left.0], ValueClass::Float32 | ValueClass::Float64) => {
                vec![left.0, right.0]
            }
            _ => Vec::new(),
        };
        sharable[instruction.result.0] = operands;
    }
    sharable
}

/// Перестановочное целое действие: генератор может поменять операнды местами.
pub(super) fn is_commutative(operator: BinaryOperator) -> bool {
    matches!(
        operator,
        BinaryOperator::Add
            | BinaryOperator::Multiply
            | BinaryOperator::BitwiseAnd
            | BinaryOperator::BitwiseOr
            | BinaryOperator::BitwiseXor
    )
}

/// Пары «аргумент перехода — параметр блока» (в обе стороны): в одном регистре переход их
/// не пересылает. Кроме составных (их содержимое копируется всегда).
fn jump_partners(function: &Function, classes: &[ValueClass]) -> Vec<Vec<usize>> {
    let mut partners = vec![Vec::new(); classes.len()];
    for block in &function.blocks {
        let Terminator::Jump { target, arguments } = &block.terminator else {
            continue;
        };
        for (argument, parameter) in arguments.iter().zip(&function.blocks[target.0].parameters) {
            if argument != parameter && classes[parameter.0] != ValueClass::Composite {
                partners[argument.0].push(parameter.0);
                partners[parameter.0].push(argument.0);
            }
        }
    }
    partners
}

/// Вес использований каждого значения: использование в блоке глубины цикла `d` весит
/// `8^d` (глубина — сколько обратных переходов накрывают блок в порядке блоков).
/// Глубина циклов каждого блока (грубо: блоки между началом и обратным переходом).
pub(super) fn loop_depths(function: &Function) -> Vec<u32> {
    let mut depth = vec![0u32; function.blocks.len()];
    for (source, block) in function.blocks.iter().enumerate() {
        for target in block.terminator.targets() {
            if target.0 <= source {
                for level in &mut depth[target.0..=source] {
                    *level += 1;
                }
            }
        }
    }
    depth
}

fn use_weights(function: &Function, value_count: usize) -> Vec<u64> {
    let depth = loop_depths(function);
    let mut weights = vec![0u64; value_count];
    for (index, block) in function.blocks.iter().enumerate() {
        let weight = 8u64.saturating_pow(depth[index].min(6));
        for instruction in &block.instructions {
            for operand in instruction.operation.operands() {
                weights[operand.0] = weights[operand.0].saturating_add(weight);
            }
            weights[instruction.result.0] = weights[instruction.result.0].saturating_add(weight);
        }
        for operand in block.terminator.operands() {
            weights[operand.0] = weights[operand.0].saturating_add(weight);
        }
    }
    weights
}

/// Отрезок жизни каждого значения в номерах команд по порядку блоков (`None` — значения
/// нет в коде; от первого до последнего места, где оно живо), те же места по блокам — с
/// «дырами» (отсортированные отрезки), и номера команд, которые вызывают функции.
#[allow(clippy::type_complexity)]
fn live_intervals(
    function: &Function,
    classes: &[ValueClass],
    value_count: usize,
    extra_operands: &std::collections::HashMap<(usize, usize), Vec<ValueId>>,
) -> (
    Vec<Option<(usize, usize)>>,
    Vec<Vec<(usize, usize)>>,
    Vec<usize>,
    Vec<Vec<u64>>,
) {
    let mut calls = Vec::new();
    let block_count = function.blocks.len();
    // Номера: начало блока (параметры), команды, переход в конце.
    let mut starts = Vec::with_capacity(block_count);
    let mut ends = Vec::with_capacity(block_count);
    let mut position = 0;
    for block in &function.blocks {
        starts.push(position);
        position += 1 + block.instructions.len();
        ends.push(position);
        position += 1;
    }
    let words = value_count.div_ceil(64);
    let mut generated = vec![vec![0u64; words]; block_count];
    let mut killed = vec![vec![0u64; words]; block_count];
    let set = |bits: &mut [u64], value: ValueId| bits[value.0 / 64] |= 1 << (value.0 % 64);
    let has = |bits: &[u64], value: usize| bits[value / 64] & (1 << (value % 64)) != 0;
    let mut intervals: Vec<Option<(usize, usize)>> = vec![None; value_count];
    let mut extend = |value: usize, at: usize| {
        let interval = &mut intervals[value];
        *interval = Some(match *interval {
            Some((start, end)) => (start.min(at), end.max(at)),
            None => (at, at),
        });
    };
    for (index, block) in function.blocks.iter().enumerate() {
        for parameter in &block.parameters {
            set(&mut killed[index], *parameter);
            extend(parameter.0, starts[index]);
        }
        for (number, instruction) in block.instructions.iter().enumerate() {
            let at = starts[index] + 1 + number;
            if calls_function(function, classes, &instruction.operation) {
                calls.push(at);
            }
            let extra = extra_operands
                .get(&(index, number))
                .map_or(&[][..], Vec::as_slice);
            for operand in instruction
                .operation
                .operands()
                .into_iter()
                .chain(extra.iter().copied())
            {
                if !has(&killed[index], operand.0) {
                    set(&mut generated[index], operand);
                }
                extend(operand.0, at);
            }
            set(&mut killed[index], instruction.result);
            extend(instruction.result.0, at);
        }
        for operand in terminator_operands(&block.terminator) {
            if !has(&killed[index], operand.0) {
                set(&mut generated[index], operand);
            }
            extend(operand.0, ends[index]);
        }
    }
    // Живость: на входе блока — то, что он читает до записи, и то, что живо на выходе и
    // не записано в нём; на выходе — то, что живо на входе следующих.
    let mut live_in = generated.clone();
    let mut live_out = vec![vec![0u64; words]; block_count];
    let successors: Vec<Vec<usize>> = function
        .blocks
        .iter()
        .map(|block| {
            block
                .terminator
                .targets()
                .iter()
                .map(|target| target.0)
                .collect()
        })
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for index in (0..block_count).rev() {
            let mut out = vec![0u64; words];
            for successor in &successors[index] {
                for (word, bits) in out.iter_mut().zip(&live_in[*successor]) {
                    *word |= bits;
                }
            }
            let mut incoming = generated[index].clone();
            for ((word, out_bits), killed_bits) in incoming.iter_mut().zip(&out).zip(&killed[index])
            {
                *word |= out_bits & !killed_bits;
            }
            if out != live_out[index] || incoming != live_in[index] {
                live_out[index] = out;
                live_in[index] = incoming;
                changed = true;
            }
        }
    }
    for index in 0..block_count {
        for value in 0..value_count {
            if has(&live_in[index], value) {
                extend(value, starts[index]);
            }
            if has(&live_out[index], value) {
                extend(value, ends[index]);
            }
        }
    }
    // Отрезки по блокам: от входа (живо на входе) или первого места в блоке (определение)
    // до выхода (живо на выходе) или последнего места (последнее чтение).
    let mut ranges: Vec<Vec<(usize, usize)>> = vec![Vec::new(); value_count];
    for (index, block) in function.blocks.iter().enumerate() {
        let mut seen: std::collections::HashMap<usize, (usize, usize)> =
            std::collections::HashMap::new();
        let mut note = |value: usize, at: usize| {
            seen.entry(value)
                .and_modify(|(_, last)| *last = at)
                .or_insert((at, at));
        };
        for parameter in &block.parameters {
            note(parameter.0, starts[index]);
        }
        for (number, instruction) in block.instructions.iter().enumerate() {
            let at = starts[index] + 1 + number;
            let extra = extra_operands
                .get(&(index, number))
                .map_or(&[][..], Vec::as_slice);
            for operand in instruction
                .operation
                .operands()
                .into_iter()
                .chain(extra.iter().copied())
            {
                note(operand.0, at);
            }
            note(instruction.result.0, at);
        }
        for operand in terminator_operands(&block.terminator) {
            note(operand.0, ends[index]);
        }
        let mut present: Vec<usize> = seen.keys().copied().collect();
        for word in 0..words {
            let mut bits = live_in[index][word] | live_out[index][word];
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let value = word * 64 + bit;
                if !seen.contains_key(&value) {
                    present.push(value);
                }
            }
        }
        for value in present {
            let local = seen.get(&value);
            let begin = if has(&live_in[index], value) {
                starts[index]
            } else {
                local.map_or(starts[index], |(first, _)| *first)
            };
            let finish = if has(&live_out[index], value) {
                ends[index]
            } else {
                local.map_or(ends[index], |(_, last)| *last)
            };
            let list = &mut ranges[value];
            // Соседние блоки подряд — один отрезок.
            match list.last_mut() {
                Some((_, last_end)) if *last_end + 1 >= begin => *last_end = finish.max(*last_end),
                _ => list.push((begin, finish)),
            }
        }
    }
    (intervals, ranges, calls, live_in)
}

/// Вызывает ли команда функцию (свою или среды выполнения). Без вызова — только команды,
/// которые генератор делает прямо в коде.
fn calls_function(function: &Function, classes: &[ValueClass], operation: &Operation) -> bool {
    match operation {
        Operation::Constant(_)
        | Operation::Unary { .. }
        | Operation::Convert { .. }
        | Operation::Math { .. }
        | Operation::Select { .. }
        | Operation::MakeStruct { .. }
        | Operation::ExtractField { .. }
        | Operation::MakeVariant { .. }
        | Operation::VariantTag { .. }
        | Operation::ExtractVariantField { .. }
        | Operation::StackSlot { .. }
        | Operation::Load { .. }
        | Operation::Store { .. }
        | Operation::FieldAddress { .. }
        | Operation::PointerCast { .. }
        | Operation::ArrayCount { .. }
        | Operation::ArrayElementAddress { .. }
        | Operation::ArrayElementAddressInside { .. }
        | Operation::ArraySlice { .. }
        | Operation::ConstantArray { .. }
        | Operation::FunctionAddress { .. }
        | Operation::InterruptEntry { .. }
        | Operation::InterruptEntryAddress { .. }
        | Operation::TextByteCount { .. }
        | Operation::TextPart { .. }
        | Operation::TextBytes { .. }
        | Operation::MakeVector { .. }
        | Operation::VectorLane { .. }
        | Operation::ReplaceVectorLane { .. }
        | Operation::ReadBytes { .. }
        | Operation::WriteBytes { .. }
        | Operation::AtomicLoad { .. }
        | Operation::AtomicStore { .. }
        | Operation::AtomicUpdate { .. }
        | Operation::AtomicCompareExchange { .. }
        | Operation::DeviceRead { .. }
        | Operation::DeviceWrite { .. }
        | Operation::RegionMark { .. }
        | Operation::RegionRewind { .. }
        | Operation::RegionAllocateArray { .. }
        | Operation::RegionCopyArray { .. }
        | Operation::MemoryBarrier
        | Operation::PauseProcessor
        | Operation::ReadTimestampCounter => false,
        // Остаток от деления дробных — функция среды.
        Operation::Binary { operator, left, .. } => {
            *operator == BinaryOperator::Remainder
                && matches!(
                    classes[left.0],
                    ValueClass::Float32 | ValueClass::Float64 | ValueClass::Vector(_)
                )
        }
        // Порядок текстов — функция среды.
        Operation::Compare {
            comparison, left, ..
        } => {
            *function.value_type(*left) == IrType::Text
                && !matches!(comparison, Comparison::Equal | Comparison::NotEqual)
        }
        _ => true,
    }
}

/// Значения, которые читает переход (условие, аргументы, результат).
fn terminator_operands(terminator: &Terminator) -> Vec<ValueId> {
    terminator.operands()
}
