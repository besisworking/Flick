//! Сколько памяти берут регионы: для каждого `region … capacity N` — сколько байтов в нём
//! займут массивы и тексты самое большее, или почему это нельзя знать до запуска
//! (`flick memory`). Подсказка, а не проверка: ёмкость по-прежнему пишет человек.
//!
//! Счёт — по IR после оптимизаций (размеры типов точные, постоянные свёрнуты):
//! - массив `count` элементов — `count × размер` и до `выравнивание − 1` байтов на
//!   выравнивание (как у `RegionAllocateArray` в машинном коде и интерпретаторе);
//! - текст `TextOf` — самая длинная запись значений (целое `int32` — 11 знаков, `float32` —
//!   16, `{x:2}` у `float64` — до 312), постоянный текст — его длина;
//! - вызов функции с регионом — её собственный счёт для этого параметра (рекурсия — не
//!   известно);
//! - ветки складываются (не «наибольшая из веток»): счёт может быть больше настоящего, но
//!   не меньше;
//! - выделение в цикле, который не создаёт регион заново и не возвращает его к отметке
//!   (регион внутри региона `region … in frame` в цикле), повторяется неизвестно сколько
//!   раз — не известно.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{
    BinaryOperator, Constant, DataLayout, Function, FunctionId, IrType, Module, Operation,
    SourcePosition, Terminator, ValueId,
};

use crate::loop_invariants::find_loops;

/// Сколько памяти займут выделения в регионе.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegionUsage {
    /// Не больше стольких байтов.
    AtMost(u64),
    /// Нельзя знать до запуска: где и почему (первые несколько причин).
    Unknown(Vec<UnknownReason>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownReason {
    pub position: Option<SourcePosition>,
    pub reason: String,
}

/// Регион программы и его счёт.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionReport {
    pub function: String,
    /// Где регион создан.
    pub position: Option<SourcePosition>,
    /// Ёмкость, если она постоянная.
    pub capacity: Option<u64>,
    pub usage: RegionUsage,
}

/// Значение параметра, известное в месте вызова (`Table.Create(frame, 16, 2048)`): счёт
/// функции зависит от её аргументов.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Known {
    Integer(i128),
    Text(String),
    Unknown,
}

/// Сколько причин «не известно» хранить у одного региона.
const MOST_REASONS: usize = 4;

impl RegionUsage {
    fn add(self, other: RegionUsage) -> RegionUsage {
        match (self, other) {
            (RegionUsage::AtMost(first), RegionUsage::AtMost(second)) => {
                RegionUsage::AtMost(first.saturating_add(second))
            }
            (RegionUsage::Unknown(mut first), RegionUsage::Unknown(second)) => {
                for reason in second {
                    if first.len() < MOST_REASONS && !first.contains(&reason) {
                        first.push(reason);
                    }
                }
                RegionUsage::Unknown(first)
            }
            (RegionUsage::Unknown(reasons), _) | (_, RegionUsage::Unknown(reasons)) => {
                RegionUsage::Unknown(reasons)
            }
        }
    }

    fn unknown(position: Option<SourcePosition>, reason: impl Into<String>) -> RegionUsage {
        RegionUsage::Unknown(vec![UnknownReason {
            position,
            reason: reason.into(),
        }])
    }

    fn is_zero(&self) -> bool {
        *self == RegionUsage::AtMost(0)
    }
}

/// Счёт каждого региона, созданного в программе (`region … capacity`).
pub fn region_reports(module: &Module) -> Vec<RegionReport> {
    let mut counter = Counter {
        module,
        layout: DataLayout::new(module),
        summaries: HashMap::new(),
        in_progress: HashSet::new(),
    };
    let mut reports = Vec::new();
    for (function_index, function) in module.functions.iter().enumerate() {
        for (block_index, block) in function.blocks.iter().enumerate() {
            for instruction in &block.instructions {
                // Регион — новый (`RegionCreate`) или внутри другого (`region … in frame`:
                // раздел, из которого регион достаётся полем `Ok`).
                let (capacity, region, region_block) = match &instruction.operation {
                    Operation::RegionCreate { capacity, .. } => {
                        (*capacity, instruction.result, block_index)
                    }
                    Operation::RegionPartition { capacity, .. } => {
                        match inner_region(function, instruction.result) {
                            Some((region, region_block)) => (*capacity, region, region_block),
                            None => continue,
                        }
                    }
                    _ => continue,
                };
                let capacity = constant_integer(function, capacity, &[])
                    .and_then(|value| u64::try_from(value).ok());
                let usage =
                    counter.usage_in(FunctionId(function_index), region, Some(region_block), &[]);
                reports.push(RegionReport {
                    function: function.name.clone(),
                    position: instruction.position,
                    capacity,
                    usage,
                });
            }
        }
    }
    reports
}

struct Counter<'a> {
    module: &'a Module,
    layout: DataLayout,
    /// Счёт функции для её параметра-региона (номер параметра) при этих аргументах.
    summaries: HashMap<(usize, usize, Vec<Known>), RegionUsage>,
    in_progress: HashSet<(usize, usize, Vec<Known>)>,
}

impl Counter<'_> {
    /// Сколько функция берёт из региона-параметра номер `parameter`.
    fn parameter_usage(
        &mut self,
        function: FunctionId,
        parameter: usize,
        arguments: Vec<Known>,
    ) -> RegionUsage {
        let key = (function.0, parameter, arguments);
        if let Some(usage) = self.summaries.get(&key) {
            return usage.clone();
        }
        let callee = &self.module.functions[function.0];
        if self.in_progress.contains(&key) {
            return RegionUsage::unknown(
                None,
                format!("`{}` calls itself with the region", callee.name),
            );
        }
        let Some(&value) = callee.parameters.get(parameter) else {
            return RegionUsage::AtMost(0);
        };
        self.in_progress.insert(key.clone());
        let usage = self.usage_in(function, value, None, &key.2);
        self.in_progress.remove(&key);
        self.summaries.insert(key, usage.clone());
        usage
    }

    /// Всё, что функция `function_id` кладёт в регион `region` (создан в блоке
    /// `region_block`; у параметра — нигде, он есть до любого цикла).
    fn usage_in(
        &mut self,
        function_id: FunctionId,
        region: ValueId,
        region_block: Option<usize>,
        arguments: &[Known],
    ) -> RegionUsage {
        let module = self.module;
        let function = &module.functions[function_id.0];
        let loops = find_loops(function);
        // Циклы, где выделение повторяется: регион создан снаружи и не возвращается к
        // отметке внутри.
        let repeating: Vec<HashSet<usize>> =
            loops
                .into_iter()
                .map(|(_, blocks)| blocks)
                .filter(|blocks| region_block.is_none_or(|block| !blocks.contains(&block)))
                .filter(|blocks| {
                    !blocks.iter().any(|block| {
                        function.blocks[*block].instructions.iter().any(|instruction| {
                        matches!(
                            instruction.operation,
                            Operation::RegionRewind { region: rewound, .. } if rewound == region
                        )
                    })
                    })
                })
                .collect();
        let mut total = RegionUsage::AtMost(0);
        for (block_index, block) in function.blocks.iter().enumerate() {
            for instruction in &block.instructions {
                // Сам регион создаётся здесь: это не выделение в нём.
                if instruction.result == region {
                    continue;
                }
                if !instruction.operation.operands().contains(&region) {
                    continue;
                }
                let usage =
                    self.operation_usage(function, &instruction.operation, region, arguments);
                let usage = if !usage.is_zero()
                    && repeating.iter().any(|blocks| blocks.contains(&block_index))
                {
                    RegionUsage::unknown(
                        instruction.position,
                        "it repeats in a loop; give each round its own region: `region scratch capacity N in frame` inside the loop",
                    )
                } else {
                    usage
                };
                let usage = match usage {
                    RegionUsage::Unknown(mut reasons) => {
                        for reason in &mut reasons {
                            reason.position = reason.position.or(instruction.position);
                        }
                        RegionUsage::Unknown(reasons)
                    }
                    known => known,
                };
                total = total.add(usage);
            }
            if let Terminator::Jump { arguments, .. } = &block.terminator
                && arguments.contains(&region)
            {
                total = total.add(RegionUsage::unknown(
                    block.position,
                    "the region is passed between parts of the function",
                ));
            }
        }
        total
    }

    /// Сколько берёт одна операция, у которой регион среди операндов.
    fn operation_usage(
        &mut self,
        function: &Function,
        operation: &Operation,
        region: ValueId,
        known: &[Known],
    ) -> RegionUsage {
        match operation {
            Operation::RegionRelease { .. }
            | Operation::RegionMark { .. }
            | Operation::RegionRewind { .. } => RegionUsage::AtMost(0),
            Operation::RegionAllocateArray { count, initial, .. } => {
                let element = self.layout.layout_of(&function.value_types[initial.0]);
                match constant_integer(function, *count, known)
                    .and_then(|count| u64::try_from(count).ok())
                {
                    Some(count) => RegionUsage::AtMost(
                        count
                            .saturating_mul(element.size)
                            .saturating_add(element.alignment.saturating_sub(1)),
                    ),
                    None => RegionUsage::unknown(
                        None,
                        "the number of elements is known only when the program runs",
                    ),
                }
            }
            Operation::RegionPartition { capacity, .. } => {
                match constant_integer(function, *capacity, known)
                    .and_then(|value| u64::try_from(value).ok())
                {
                    // Регион внутри региона: заголовок (24 байта, выравнивание 8) и память с
                    // выравниванием 64 — как в машинном коде и интерпретаторе.
                    Some(capacity) => RegionUsage::AtMost(capacity.saturating_add(7 + 24 + 63)),
                    None => RegionUsage::unknown(None, "the size of the part is not a constant"),
                }
            }
            Operation::TextFormat {
                values,
                fraction_digits,
                ..
            } => {
                let mut total = RegionUsage::AtMost(0);
                for (value, digits) in values.iter().zip(fraction_digits) {
                    total = total.add(longest_text(function, *value, *digits, known));
                }
                total
            }
            Operation::TextConcatenate { first, second, .. } => {
                longest_text(function, *first, None, known)
                    .add(longest_text(function, *second, None, known))
            }
            Operation::TextFromBytes { .. } => {
                RegionUsage::unknown(None, "the text is as long as the bytes it comes from")
            }
            Operation::FileRead { .. } => {
                RegionUsage::unknown(None, "a file is as long as it is on the disk")
            }
            Operation::RegionCopyArray { .. } => {
                RegionUsage::unknown(None, "the copy is as long as the array it copies")
            }
            Operation::RegionGrowArray { count, initial, .. } => {
                // Рост продлевает последнее выделение: считаем весь новый массив с запасом
                // (старая часть уже посчитана на своём месте выделения).
                let element = self.layout.layout_of(&function.value_types[initial.0]);
                match constant_integer(function, *count, known)
                    .and_then(|count| u64::try_from(count).ok())
                {
                    Some(count) => RegionUsage::AtMost(
                        count
                            .saturating_mul(element.size)
                            .saturating_add(element.alignment.saturating_sub(1)),
                    ),
                    None => RegionUsage::unknown(
                        None,
                        "the number of elements is known only when the program runs",
                    ),
                }
            }
            Operation::Call {
                function: callee,
                arguments,
            } => {
                let passed: Vec<Known> = arguments
                    .iter()
                    .map(|argument| known_value(function, *argument, known))
                    .collect();
                let mut total = RegionUsage::AtMost(0);
                for (position, argument) in arguments.iter().enumerate() {
                    if *argument == region {
                        total = total.add(self.parameter_usage(*callee, position, passed.clone()));
                    }
                }
                // Причина изнутри вызванной функции — на месте вызова, с её именем: так
                // видно, какая строка своей программы зависит от данных.
                match total {
                    RegionUsage::Unknown(reasons) => {
                        let name = &self.module.functions[callee.0].name;
                        let mut moved: Vec<UnknownReason> = Vec::new();
                        for reason in reasons {
                            let reason = UnknownReason {
                                position: None,
                                reason: if reason.reason.starts_with("in `") {
                                    reason.reason
                                } else {
                                    format!("in `{name}`: {}", reason.reason)
                                },
                            };
                            if !moved.contains(&reason) {
                                moved.push(reason);
                            }
                        }
                        RegionUsage::Unknown(moved)
                    }
                    known => known,
                }
            }
            other => RegionUsage::unknown(
                None,
                format!(
                    "the region goes into `{}`, which the count does not follow",
                    operation_name(other)
                ),
            ),
        }
    }
}

/// Самая длинная запись значения текстом (как у `Console.Print`, `{x:digits}`).
fn longest_text(
    function: &Function,
    value: ValueId,
    digits: Option<u8>,
    known: &[Known],
) -> RegionUsage {
    let digits = u64::from(digits.unwrap_or(0));
    let float_length = |is_float32: bool| match (is_float32, digits > 0) {
        // Самая короткая точная запись: `-1.1754944e-38`, `-2.2250738585072014e-308`.
        (true, false) => 16,
        (false, false) => 24,
        // С цифрами — все цифры целой части: `float32` до 39, `float64` до 309, знак и точка.
        (true, true) => 41 + digits,
        (false, true) => 311 + digits,
    };
    let length = match &function.value_types[value.0] {
        IrType::Boolean => 5,
        IrType::Integer(integer) => {
            let bits = integer.bits;
            let largest: u128 = if integer.is_signed {
                1u128 << (bits - 1)
            } else {
                u128::MAX >> (128 - bits)
            };
            largest.to_string().len() as u64 + u64::from(integer.is_signed)
        }
        IrType::Float32 => float_length(true),
        IrType::Float64 => float_length(false),
        IrType::Vector(lanes) => {
            let lanes = u64::from(*lanes);
            lanes * float_length(true) + 2 + 2 * lanes.saturating_sub(1)
        }
        IrType::Text => match constant_text(function, value, known) {
            Some(text) => text.len() as u64,
            None => {
                return RegionUsage::unknown(
                    None,
                    "a text value is as long as it turns out when the program runs",
                );
            }
        },
        _ => return RegionUsage::unknown(None, "this value has no fixed longest text"),
    };
    RegionUsage::AtMost(length)
}

/// Регион внутри региона из раздела `made`: значение поля `Ok` и его блок.
fn inner_region(function: &Function, made: ValueId) -> Option<(ValueId, usize)> {
    function
        .blocks
        .iter()
        .enumerate()
        .find_map(|(block_index, block)| {
            block
                .instructions
                .iter()
                .find_map(|instruction| match instruction.operation {
                    Operation::ExtractVariantField {
                        value, field: 0, ..
                    } if value == made => Some((instruction.result, block_index)),
                    _ => None,
                })
        })
}

/// Определение значения (команда, которая его вычисляет).
fn definition(function: &Function, value: ValueId) -> Option<&Operation> {
    function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .find(|instruction| instruction.result == value)
        .map(|instruction| &instruction.operation)
}

/// Номер параметра функции, если значение — параметр.
fn parameter_index(function: &Function, value: ValueId) -> Option<usize> {
    function
        .parameters
        .iter()
        .position(|parameter| *parameter == value)
}

/// Значение, известное до запуска: постоянная или параметр с известным аргументом.
fn known_value(function: &Function, value: ValueId, known: &[Known]) -> Known {
    if let Some(number) = constant_integer(function, value, known) {
        return Known::Integer(number);
    }
    match constant_text(function, value, known) {
        Some(text) => Known::Text(text),
        None => Known::Unknown,
    }
}

fn constant_text(function: &Function, value: ValueId, known: &[Known]) -> Option<String> {
    if let Some(index) = parameter_index(function, value) {
        return match known.get(index) {
            Some(Known::Text(text)) => Some(text.clone()),
            _ => None,
        };
    }
    match definition(function, value)? {
        Operation::Constant(Constant::Text(text)) => Some(text.clone()),
        _ => None,
    }
}

/// Значение целого, если оно известно (постоянная, известный аргумент и простые действия
/// над ними).
fn constant_integer(function: &Function, value: ValueId, known: &[Known]) -> Option<i128> {
    constant_integer_at(function, value, known, 8)
}

fn constant_integer_at(
    function: &Function,
    value: ValueId,
    known: &[Known],
    depth: u32,
) -> Option<i128> {
    if depth == 0 {
        return None;
    }
    if let Some(index) = parameter_index(function, value) {
        return match known.get(index) {
            Some(Known::Integer(number)) => Some(*number),
            _ => None,
        };
    }
    match definition(function, value)? {
        Operation::Constant(Constant::Integer(number)) => Some(*number),
        Operation::Binary {
            operator,
            left,
            right,
            ..
        } => {
            let left = constant_integer_at(function, *left, known, depth - 1)?;
            let right = constant_integer_at(function, *right, known, depth - 1)?;
            match operator {
                BinaryOperator::Add => left.checked_add(right),
                BinaryOperator::Subtract => left.checked_sub(right),
                BinaryOperator::Multiply => left.checked_mul(right),
                BinaryOperator::Divide => left.checked_div(right),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Имя вида операции: `GpuTextureCreate` из `GpuTextureCreate { … }`.
fn operation_name(operation: &Operation) -> String {
    let written = format!("{operation:?}");
    written
        .split(|character: char| !character.is_alphanumeric())
        .next()
        .unwrap_or("operation")
        .to_string()
}
