//! Перевод одной функции IR в функцию Cranelift.

use std::collections::{HashMap, HashSet};

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block as MachineBlock, BlockArg, Endianness, FuncRef, GlobalValue, InstBuilder,
    MemFlagsData, StackSlotData, StackSlotKind, TrapCode, Value, types,
};
use cranelift_codegen::isa::TargetFrontendConfig;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, Linkage, Module as CodeModule};
use intermediate_representation::{
    ArithmeticMode, AudioRequest, BinaryOperator, BlockId, Comparison, Constant, ConversionMode,
    DataLayout, EnumId, Function, FunctionId, IntegerType, IrType, MathFunction, Module,
    NetworkRequest, Operation, ScreenRequest, Terminator, TrapCode as IrTrapCode, UnaryOperator,
    ValueId,
};

use crate::{CompiledFunctions, RuntimeTrap, is_aggregate, machine_type, register_fields};

type TranslationResult<T> = Result<T, String>;

/// Функции среды выполнения и других модулей, которые вызывает переводимая функция.
struct ExternalFunctions {
    callees: HashMap<FunctionId, FuncRef>,
    trap_handler: FuncRef,
    /// Остаток от деления дробных: в процессоре такой команды нет, его считает среда выполнения.
    float32_remainder: Option<FuncRef>,
    float64_remainder: Option<FuncRef>,
    /// Создание и освобождение регионов — работа среды выполнения (память у системы).
    region_create: Option<FuncRef>,
    /// Регион `GpuArray` (общая с видеокартой память, если она подключена).
    gpu_region_create: Option<FuncRef>,
    region_release: Option<FuncRef>,
    read_timestamp_counter: Option<FuncRef>,
    /// Функции текста: склейка, значение текстом, число из текста.
    text_functions: Option<[FuncRef; 3]>,
    /// Временная память текстов: место и возврат к месту.
    text_temporaries: Option<[FuncRef; 2]>,
    /// Отпечаток текста.
    text_hash: Option<FuncRef>,
    /// Раздел региона: функция среды выполнения.
    region_partition: Option<FuncRef>,
    /// Память устройства: выдать и вернуть.
    dma_allocate: Option<FuncRef>,
    dma_release: Option<FuncRef>,
    port_read: Option<FuncRef>,
    port_write: Option<FuncRef>,
    /// Файлы и время: чтение, запись, есть ли, удаление, наносекунды, сон.
    system_functions: Option<[FuncRef; 6]>,
    /// Экран: открыть, показать, вопрос о вводе, мышь, закрыть (`SCREEN_OPEN_NAME`…).
    screen_functions: Option<[FuncRef; 9]>,
    /// Вывод звука: открыть, сколько нужно, отдать, открыт ли, закрыть (`AUDIO_OPEN_NAME`…).
    audio_functions: Option<[FuncRef; 5]>,
    network_functions: Option<[FuncRef; 9]>,
    /// `Benchmark.Keep`: пустая функция среды выполнения, которой отдаётся значение.
    keep_value: Option<FuncRef>,
    /// `Gpu.Run` и `Gpu.Draw` на видеокарте (`GPU_RUN_NAME`, `GPU_DRAW_NAME`).
    gpu_run: Option<FuncRef>,
    gpu_draw: Option<FuncRef>,
    /// Обращение процессора к точкам текстуры (`GPU_HOST_ACCESS_NAME`).
    gpu_host_access: Option<FuncRef>,
    /// Порядок двух текстов (−1, 0, 1) и текст из байтов в регионе.
    text_order: Option<FuncRef>,
    text_from_bytes: Option<FuncRef>,
    /// Функции вывода: целое, дробное, `boolean`, текст, вектор, перевод строки.
    print: Option<[FuncRef; 6]>,
    /// Переходники задач `parallel` и функция среды выполнения, которая их запускает.
    task_thunks: HashMap<FunctionId, FuncRef>,
    run_parallel: Option<FuncRef>,
    timestamp_counter_frequency: Option<FuncRef>,
    processor_features: Option<FuncRef>,
    pause_processor: Option<FuncRef>,
    /// Адреса байтов текстовых констант этой функции.
    texts: HashMap<String, GlobalValue>,
    /// Данные постоянных таблиц функции: по значению `constant_array`.
    constant_arrays: HashMap<ValueId, GlobalValue>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn translate_function<M: CodeModule>(
    target: &mut M,
    module: &Module,
    layout: &DataLayout,
    compiled: &CompiledFunctions,
    trap_handler: FuncId,
    function_id: FunctionId,
    context: &mut Context,
    builder_context: &mut FunctionBuilderContext,
    trap_sites: &mut Vec<intermediate_representation::SourcePosition>,
) -> TranslationResult<()> {
    let function = &module.functions[function_id.0];
    let mut external =
        declare_external_functions(target, compiled, trap_handler, function, context)?;
    for block in &function.blocks {
        for instruction in &block.instructions {
            if let Operation::ConstantArray { .. } = instruction.operation {
                let Some(id) = compiled
                    .constant_arrays
                    .get(&(function_id, instruction.result))
                else {
                    return Err("a constant array was not placed in data".to_string());
                };
                let data = target.declare_data_in_func(*id, &mut context.func);
                external.constant_arrays.insert(instruction.result, data);
            }
        }
    }
    let frontend = target.target_config();
    let builder = FunctionBuilder::new(&mut context.func, builder_context);
    let mut translator = Translator {
        builder,
        module,
        layout,
        function,
        frontend,
        pointer: frontend.pointer_type(),
        values: HashMap::new(),
        blocks: Vec::new(),
        aggregate_parameter_slots: HashMap::new(),
        external,
        return_pointer: None,
        array_parts: HashMap::new(),
        position: None,
        trap_sites: std::mem::take(trap_sites),
    };
    let translated = translator.translate();
    *trap_sites = std::mem::take(&mut translator.trap_sites);
    translated?;
    translator.builder.seal_all_blocks();
    translator.builder.finalize(frontend);
    Ok(())
}

fn declare_external_functions<M: CodeModule>(
    target: &mut M,
    compiled: &CompiledFunctions,
    trap_handler: FuncId,
    function: &Function,
    context: &mut Context,
) -> TranslationResult<ExternalFunctions> {
    let mut callees = HashMap::new();
    let mut task_thunks = HashMap::new();
    let mut texts = HashMap::new();
    let mut remainder_types = HashSet::new();
    for block in &function.blocks {
        for instruction in &block.instructions {
            match &instruction.operation {
                Operation::Call {
                    function: callee, ..
                }
                | Operation::FunctionAddress { function: callee } => {
                    let Some(id) = compiled.functions.get(callee) else {
                        return Err(format!("calls function {} that was not compiled", callee.0));
                    };
                    if let std::collections::hash_map::Entry::Vacant(entry) = callees.entry(*callee)
                    {
                        entry.insert(target.declare_func_in_func(*id, &mut context.func));
                    }
                }
                Operation::Parallel { calls } => {
                    for call in calls {
                        let Some(thunk) = compiled.task_thunks.get(&call.function) else {
                            return Err(format!("the task {} has no thunk", call.function.0));
                        };
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            task_thunks.entry(call.function)
                        {
                            entry.insert(target.declare_func_in_func(*thunk, &mut context.func));
                        }
                    }
                }
                Operation::Constant(Constant::Text(text)) => {
                    if !texts.contains_key(text) {
                        let Some(id) = compiled.texts.get(text) else {
                            return Err("a text constant was not placed in data".to_string());
                        };
                        texts.insert(
                            text.clone(),
                            target.declare_data_in_func(*id, &mut context.func),
                        );
                    }
                }
                Operation::Binary {
                    operator: BinaryOperator::Remainder,
                    left,
                    ..
                } => {
                    let left_type = function.value_type(*left);
                    if matches!(left_type, IrType::Float32 | IrType::Float64) {
                        remainder_types.insert(left_type.clone());
                    }
                }
                _ => {}
            }
        }
    }
    let mut declare_remainder =
        |name: &str, float_type: types::Type| -> TranslationResult<FuncRef> {
            let mut signature = target.make_signature();
            signature.params.push(AbiParam::new(float_type));
            signature.params.push(AbiParam::new(float_type));
            signature.returns.push(AbiParam::new(float_type));
            let id = target
                .declare_function(name, Linkage::Import, &signature)
                .map_err(|error| error.to_string())?;
            Ok(target.declare_func_in_func(id, &mut context.func))
        };
    let float32_remainder = if remainder_types.contains(&IrType::Float32) {
        Some(declare_remainder(
            crate::FLOAT32_REMAINDER_NAME,
            types::F32,
        )?)
    } else {
        None
    };
    let float64_remainder = if remainder_types.contains(&IrType::Float64) {
        Some(declare_remainder(
            crate::FLOAT64_REMAINDER_NAME,
            types::F64,
        )?)
    } else {
        None
    };
    let uses = |wanted: fn(&Operation) -> bool| {
        function.blocks.iter().any(|block| {
            block
                .instructions
                .iter()
                .any(|instruction| wanted(&instruction.operation))
        })
    };
    let run_parallel = if uses(|operation| matches!(operation, Operation::Parallel { .. })) {
        let pointer = target.target_config().pointer_type();
        let mut signature = target.make_signature();
        signature.params.push(AbiParam::new(pointer));
        signature.params.push(AbiParam::new(types::I64));
        let id = target
            .declare_function(crate::RUN_PARALLEL_NAME, Linkage::Import, &signature)
            .map_err(|error| error.to_string())?;
        Some(target.declare_func_in_func(id, &mut context.func))
    } else {
        None
    };
    let text_functions = if uses(|operation| {
        matches!(
            operation,
            Operation::TextConcatenate { .. }
                | Operation::TextFormat { .. }
                | Operation::TextTemporary { .. }
                | Operation::TextParse { .. }
        )
    }) {
        let pointer = target.target_config().pointer_type();
        let signatures: [(&str, Vec<types::Type>); 3] = [
            (
                crate::TEXT_CONCATENATE_NAME,
                vec![pointer, pointer, types::I64, pointer, types::I64, pointer],
            ),
            (
                crate::TEXT_FORMAT_NAME,
                vec![
                    pointer,
                    types::I64,
                    types::I64,
                    types::I64,
                    types::F64,
                    types::F64,
                    types::F64,
                    types::F64,
                    pointer,
                    types::I8,
                ],
            ),
            (
                crate::TEXT_PARSE_NAME,
                vec![
                    pointer,
                    types::I64,
                    types::I64,
                    types::I64,
                    pointer,
                    pointer,
                ],
            ),
        ];
        let mut references = Vec::new();
        for (name, parameters) in signatures {
            let mut signature = target.make_signature();
            for parameter in parameters {
                signature.params.push(AbiParam::new(parameter));
            }
            signature.returns.push(AbiParam::new(types::I8));
            let id = target
                .declare_function(name, Linkage::Import, &signature)
                .map_err(|error| error.to_string())?;
            references.push(target.declare_func_in_func(id, &mut context.func));
        }
        references.try_into().ok()
    } else {
        None
    };
    let text_temporaries = if uses(|operation| {
        matches!(
            operation,
            Operation::TextTemporaryMark | Operation::TextTemporaryRelease { .. }
        )
    }) {
        let mut mark = target.make_signature();
        mark.returns.push(AbiParam::new(types::I64));
        let mut release = target.make_signature();
        release.params.push(AbiParam::new(types::I64));
        let mut references = Vec::new();
        for (name, signature) in [
            (crate::TEXT_TEMPORARY_MARK_NAME, mark),
            (crate::TEXT_TEMPORARY_RELEASE_NAME, release),
        ] {
            let id = target
                .declare_function(name, Linkage::Import, &signature)
                .map_err(|error| error.to_string())?;
            references.push(target.declare_func_in_func(id, &mut context.func));
        }
        references.try_into().ok()
    } else {
        None
    };
    let text_hash = if uses(|operation| matches!(operation, Operation::TextHash { .. })) {
        let pointer = target.target_config().pointer_type();
        let mut signature = target.make_signature();
        signature.params.push(AbiParam::new(pointer));
        signature.params.push(AbiParam::new(types::I64));
        signature.returns.push(AbiParam::new(types::I64));
        let id = target
            .declare_function(crate::TEXT_HASH_NAME, Linkage::Import, &signature)
            .map_err(|error| error.to_string())?;
        Some(target.declare_func_in_func(id, &mut context.func))
    } else {
        None
    };
    // Порядок текстов нужен только для `< <= > >=` над текстом.
    let orders_texts = function.blocks.iter().any(|block| {
        block.instructions.iter().any(|instruction| {
            matches!(
                instruction.operation,
                Operation::Compare { comparison, left, .. }
                    if !matches!(comparison, Comparison::Equal | Comparison::NotEqual)
                        && *function.value_type(left) == IrType::Text
            )
        })
    });
    let text_order = if orders_texts {
        let pointer = target.target_config().pointer_type();
        let mut signature = target.make_signature();
        for parameter in [pointer, types::I64, pointer, types::I64] {
            signature.params.push(AbiParam::new(parameter));
        }
        signature.returns.push(AbiParam::new(types::I64));
        let id = target
            .declare_function(crate::TEXT_ORDER_NAME, Linkage::Import, &signature)
            .map_err(|error| error.to_string())?;
        Some(target.declare_func_in_func(id, &mut context.func))
    } else {
        None
    };
    let text_from_bytes = if uses(|operation| matches!(operation, Operation::TextFromBytes { .. }))
    {
        let pointer = target.target_config().pointer_type();
        let mut signature = target.make_signature();
        for parameter in [pointer, pointer, types::I64, pointer] {
            signature.params.push(AbiParam::new(parameter));
        }
        signature.returns.push(AbiParam::new(types::I8));
        let id = target
            .declare_function(crate::TEXT_FROM_BYTES_NAME, Linkage::Import, &signature)
            .map_err(|error| error.to_string())?;
        Some(target.declare_func_in_func(id, &mut context.func))
    } else {
        None
    };
    let print = if uses(|operation| matches!(operation, Operation::Print { .. })) {
        let pointer = target.target_config().pointer_type();
        let signatures: [(&str, Vec<types::Type>); 6] = [
            (crate::PRINT_INTEGER_NAME, vec![types::I64, types::I8]),
            (crate::PRINT_FLOAT_NAME, vec![types::F64, types::I8]),
            (crate::PRINT_BOOLEAN_NAME, vec![types::I8]),
            (crate::PRINT_TEXT_NAME, vec![pointer, types::I64]),
            (
                crate::PRINT_VECTOR_NAME,
                vec![types::I64, types::F64, types::F64, types::F64, types::F64],
            ),
            (crate::PRINT_NEWLINE_NAME, Vec::new()),
        ];
        let mut references = Vec::new();
        for (name, parameters) in signatures {
            let mut signature = target.make_signature();
            for parameter in parameters {
                signature.params.push(AbiParam::new(parameter));
            }
            let id = target
                .declare_function(name, Linkage::Import, &signature)
                .map_err(|error| error.to_string())?;
            references.push(target.declare_func_in_func(id, &mut context.func));
        }
        references.try_into().ok()
    } else {
        None
    };
    let region_partition =
        if uses(|operation| matches!(operation, Operation::RegionPartition { .. })) {
            let pointer = target.target_config().pointer_type();
            let mut signature = target.make_signature();
            for parameter in [pointer, types::I64, pointer] {
                signature.params.push(AbiParam::new(parameter));
            }
            signature.returns.push(AbiParam::new(types::I8));
            let id = target
                .declare_function(crate::REGION_PARTITION_NAME, Linkage::Import, &signature)
                .map_err(|error| error.to_string())?;
            Some(target.declare_func_in_func(id, &mut context.func))
        } else {
            None
        };
    let dma_allocate = if uses(|operation| matches!(operation, Operation::DmaAllocate { .. })) {
        let mut signature = target.make_signature();
        signature.params.push(AbiParam::new(types::I64));
        signature.returns.push(AbiParam::new(types::I64));
        let id = target
            .declare_function(crate::DMA_ALLOCATE_NAME, Linkage::Import, &signature)
            .map_err(|error| error.to_string())?;
        Some(target.declare_func_in_func(id, &mut context.func))
    } else {
        None
    };
    let dma_release = if uses(|operation| matches!(operation, Operation::DmaRelease { .. })) {
        let mut signature = target.make_signature();
        signature.params.push(AbiParam::new(types::I64));
        let id = target
            .declare_function(crate::DMA_RELEASE_NAME, Linkage::Import, &signature)
            .map_err(|error| error.to_string())?;
        Some(target.declare_func_in_func(id, &mut context.func))
    } else {
        None
    };
    let port_read = if uses(|operation| matches!(operation, Operation::PortRead { .. })) {
        let mut signature = target.make_signature();
        signature.params.push(AbiParam::new(types::I16));
        signature.returns.push(AbiParam::new(types::I64));
        let id = target
            .declare_function(crate::PORT_READ_NAME, Linkage::Import, &signature)
            .map_err(|error| error.to_string())?;
        Some(target.declare_func_in_func(id, &mut context.func))
    } else {
        None
    };
    let port_write = if uses(|operation| matches!(operation, Operation::PortWrite { .. })) {
        let mut signature = target.make_signature();
        signature.params.push(AbiParam::new(types::I16));
        signature.params.push(AbiParam::new(types::I64));
        let id = target
            .declare_function(crate::PORT_WRITE_NAME, Linkage::Import, &signature)
            .map_err(|error| error.to_string())?;
        Some(target.declare_func_in_func(id, &mut context.func))
    } else {
        None
    };
    let system_functions = if uses(|operation| {
        matches!(
            operation,
            Operation::FileRead { .. }
                | Operation::FileWrite { .. }
                | Operation::FileExists { .. }
                | Operation::FileChange { .. }
                | Operation::ClockRead { .. }
                | Operation::ClockSleep { .. }
        )
    }) {
        let pointer = target.target_config().pointer_type();
        let signatures: [(&str, Vec<types::Type>, Option<types::Type>); 6] = [
            (
                crate::FILE_READ_NAME,
                vec![pointer, pointer, types::I64, types::I8, pointer],
                Some(types::I8),
            ),
            (
                crate::FILE_WRITE_NAME,
                vec![pointer, types::I64, pointer, types::I64],
                Some(types::I8),
            ),
            (
                crate::FILE_EXISTS_NAME,
                vec![pointer, types::I64, types::I8],
                Some(types::I8),
            ),
            (
                crate::FILE_CHANGE_NAME,
                vec![types::I8, pointer, types::I64, pointer, types::I64],
                Some(types::I8),
            ),
            (crate::CLOCK_READ_NAME, vec![types::I8], Some(types::I64)),
            (crate::CLOCK_SLEEP_NAME, vec![types::I64], None),
        ];
        let mut references = Vec::new();
        for (name, parameters, returned) in signatures {
            let mut signature = target.make_signature();
            for parameter in parameters {
                signature.params.push(AbiParam::new(parameter));
            }
            if let Some(returned) = returned {
                signature.returns.push(AbiParam::new(returned));
            }
            let id = target
                .declare_function(name, Linkage::Import, &signature)
                .map_err(|error| error.to_string())?;
            references.push(target.declare_func_in_func(id, &mut context.func));
        }
        references.try_into().ok()
    } else {
        None
    };
    let screen_functions = if uses(|operation| matches!(operation, Operation::Screen { .. })) {
        let pointer = target.target_config().pointer_type();
        let signatures: [(&str, Vec<types::Type>, Option<types::Type>); 9] = [
            (
                crate::SCREEN_OPEN_NAME,
                vec![types::I32, types::I32, pointer, types::I64],
                Some(types::I8),
            ),
            (
                crate::SCREEN_SHOW_NAME,
                vec![pointer, types::I64, types::I32, types::I32, types::I8],
                Some(types::I8),
            ),
            (
                crate::SCREEN_QUERY_NAME,
                vec![types::I32, types::I32],
                Some(types::I8),
            ),
            (crate::SCREEN_MOUSE_NAME, vec![types::I8], Some(types::F32)),
            (crate::SCREEN_CLOSE_NAME, Vec::new(), None),
            (
                crate::GAMEPAD_QUERY_NAME,
                vec![types::I32, types::I32, types::I32],
                Some(types::I8),
            ),
            (
                crate::GAMEPAD_AXIS_NAME,
                vec![types::I32, types::I32],
                Some(types::F32),
            ),
            (
                crate::GAMEPAD_VIBRATE_NAME,
                vec![types::I32, types::F32, types::F32],
                None,
            ),
            (crate::SCREEN_TYPED_TEXT_NAME, vec![pointer], None),
        ];
        let mut references = Vec::new();
        for (name, parameters, returned) in signatures {
            let mut signature = target.make_signature();
            for parameter in parameters {
                signature.params.push(AbiParam::new(parameter));
            }
            if let Some(returned) = returned {
                signature.returns.push(AbiParam::new(returned));
            }
            let id = target
                .declare_function(name, Linkage::Import, &signature)
                .map_err(|error| error.to_string())?;
            references.push(target.declare_func_in_func(id, &mut context.func));
        }
        references.try_into().ok()
    } else {
        None
    };
    let audio_functions = if uses(|operation| matches!(operation, Operation::Audio { .. })) {
        let pointer = target.target_config().pointer_type();
        let signatures: [(&str, Vec<types::Type>, Option<types::Type>); 5] = [
            (crate::AUDIO_OPEN_NAME, vec![types::I32], Some(types::I8)),
            (
                crate::AUDIO_FRAMES_WANTED_NAME,
                Vec::new(),
                Some(types::I64),
            ),
            (
                crate::AUDIO_WRITE_NAME,
                vec![pointer, types::I64],
                Some(types::I64),
            ),
            (crate::AUDIO_IS_OPEN_NAME, Vec::new(), Some(types::I8)),
            (crate::AUDIO_CLOSE_NAME, Vec::new(), None),
        ];
        let mut references = Vec::new();
        for (name, parameters, returned) in signatures {
            let mut signature = target.make_signature();
            for parameter in parameters {
                signature.params.push(AbiParam::new(parameter));
            }
            if let Some(returned) = returned {
                signature.returns.push(AbiParam::new(returned));
            }
            let id = target
                .declare_function(name, Linkage::Import, &signature)
                .map_err(|error| error.to_string())?;
            references.push(target.declare_func_in_func(id, &mut context.func));
        }
        references.try_into().ok()
    } else {
        None
    };
    let network_functions = if uses(|operation| matches!(operation, Operation::Network { .. })) {
        let pointer = target.target_config().pointer_type();
        let word = types::I64;
        let signatures: [(&str, Vec<types::Type>, Option<types::Type>); 9] = [
            (crate::NETWORK_UDP_OPEN_NAME, vec![types::I32], Some(word)),
            (crate::NETWORK_UDP_PORT_NAME, vec![word], Some(word)),
            (
                crate::NETWORK_UDP_SEND_NAME,
                vec![word, word, word, types::I32, pointer, word],
                Some(word),
            ),
            (
                crate::NETWORK_UDP_RECEIVE_NAME,
                vec![word, pointer, word],
                Some(word),
            ),
            (crate::NETWORK_UDP_SENDER_NAME, vec![types::I32], Some(word)),
            (crate::NETWORK_UDP_CLOSE_NAME, vec![word], None),
            (crate::NETWORK_RESOLVE_NAME, vec![pointer, word], Some(word)),
            (
                crate::NETWORK_RESOLVED_ADDRESS_NAME,
                vec![types::I32, types::I32],
                Some(word),
            ),
            (
                crate::NETWORK_TCP_NAME,
                vec![types::I32, word, word, word, word, pointer, word],
                Some(word),
            ),
        ];
        let mut references = Vec::new();
        for (name, parameters, returned) in signatures {
            let mut signature = target.make_signature();
            for parameter in parameters {
                signature.params.push(AbiParam::new(parameter));
            }
            if let Some(returned) = returned {
                signature.returns.push(AbiParam::new(returned));
            }
            let id = target
                .declare_function(name, Linkage::Import, &signature)
                .map_err(|error| error.to_string())?;
            references.push(target.declare_func_in_func(id, &mut context.func));
        }
        references.try_into().ok()
    } else {
        None
    };
    let gpu_run = if uses(|operation| matches!(operation, Operation::GpuRun { .. })) {
        let pointer = target.target_config().pointer_type();
        let mut signature = target.make_signature();
        for parameter in [types::I64, types::I32, types::I32, types::I32, pointer] {
            signature.params.push(AbiParam::new(parameter));
        }
        signature.returns.push(AbiParam::new(types::I8));
        let id = target
            .declare_function(crate::GPU_RUN_NAME, Linkage::Import, &signature)
            .map_err(|error| error.to_string())?;
        Some(target.declare_func_in_func(id, &mut context.func))
    } else {
        None
    };
    let gpu_draw = if uses(|operation| matches!(operation, Operation::GpuDraw { .. })) {
        let pointer = target.target_config().pointer_type();
        let mut signature = target.make_signature();
        for parameter in [types::I64, types::I64, types::I8, pointer] {
            signature.params.push(AbiParam::new(parameter));
        }
        signature.returns.push(AbiParam::new(types::I8));
        let id = target
            .declare_function(crate::GPU_DRAW_NAME, Linkage::Import, &signature)
            .map_err(|error| error.to_string())?;
        Some(target.declare_func_in_func(id, &mut context.func))
    } else {
        None
    };
    let gpu_host_access = if uses(|operation| matches!(operation, Operation::GpuHostAccess { .. }))
    {
        let pointer = target.target_config().pointer_type();
        let mut signature = target.make_signature();
        for parameter in [pointer, types::I64, types::I32] {
            signature.params.push(AbiParam::new(parameter));
        }
        signature.returns.push(AbiParam::new(types::I8));
        let id = target
            .declare_function(crate::GPU_HOST_ACCESS_NAME, Linkage::Import, &signature)
            .map_err(|error| error.to_string())?;
        Some(target.declare_func_in_func(id, &mut context.func))
    } else {
        None
    };
    let keep_value = if uses(|operation| matches!(operation, Operation::KeepValue { .. })) {
        let mut signature = target.make_signature();
        signature.params.push(AbiParam::new(types::I64));
        let id = target
            .declare_function(crate::KEEP_VALUE_NAME, Linkage::Import, &signature)
            .map_err(|error| error.to_string())?;
        Some(target.declare_func_in_func(id, &mut context.func))
    } else {
        None
    };
    let mut declare_runtime =
        |name: &str, returns: Option<types::Type>| -> TranslationResult<FuncRef> {
            let mut signature = target.make_signature();
            if let Some(returned) = returns {
                signature.returns.push(AbiParam::new(returned));
            }
            let id = target
                .declare_function(name, Linkage::Import, &signature)
                .map_err(|error| error.to_string())?;
            Ok(target.declare_func_in_func(id, &mut context.func))
        };
    let read_timestamp_counter =
        if uses(|operation| matches!(operation, Operation::ReadTimestampCounter)) {
            Some(declare_runtime(
                crate::READ_TIMESTAMP_COUNTER_NAME,
                Some(types::I64),
            )?)
        } else {
            None
        };
    let processor_features = if uses(|operation| matches!(operation, Operation::ProcessorFeatures))
    {
        Some(declare_runtime(
            crate::PROCESSOR_FEATURES_NAME,
            Some(types::I64),
        )?)
    } else {
        None
    };
    let timestamp_counter_frequency =
        if uses(|operation| matches!(operation, Operation::TimestampCounterFrequency)) {
            Some(declare_runtime(
                crate::TIMESTAMP_COUNTER_FREQUENCY_NAME,
                Some(types::I64),
            )?)
        } else {
            None
        };
    let pause_processor = if uses(|operation| matches!(operation, Operation::PauseProcessor)) {
        Some(declare_runtime(crate::PAUSE_PROCESSOR_NAME, None)?)
    } else {
        None
    };
    let uses_regions = function.blocks.iter().any(|block| {
        block.instructions.iter().any(|instruction| {
            matches!(
                instruction.operation,
                Operation::RegionCreate { .. } | Operation::RegionRelease { .. }
            )
        })
    });
    let (region_create, region_release, gpu_region_create) = if uses_regions {
        let pointer = target.target_config().pointer_type();
        let mut create_signature = target.make_signature();
        create_signature.params.push(AbiParam::new(types::I64));
        create_signature.returns.push(AbiParam::new(pointer));
        let mut release_signature = target.make_signature();
        release_signature.params.push(AbiParam::new(pointer));
        let create = target
            .declare_function(
                crate::REGION_CREATE_NAME,
                Linkage::Import,
                &create_signature,
            )
            .map_err(|error| error.to_string())?;
        let release = target
            .declare_function(
                crate::REGION_RELEASE_NAME,
                Linkage::Import,
                &release_signature,
            )
            .map_err(|error| error.to_string())?;
        let gpu_create = target
            .declare_function(
                crate::GPU_REGION_CREATE_NAME,
                Linkage::Import,
                &create_signature,
            )
            .map_err(|error| error.to_string())?;
        (
            Some(target.declare_func_in_func(create, &mut context.func)),
            Some(target.declare_func_in_func(release, &mut context.func)),
            Some(target.declare_func_in_func(gpu_create, &mut context.func)),
        )
    } else {
        (None, None, None)
    };
    let trap_handler = target.declare_func_in_func(trap_handler, &mut context.func);
    Ok(ExternalFunctions {
        callees,
        trap_handler,
        float32_remainder,
        float64_remainder,
        region_create,
        region_release,
        gpu_region_create,
        read_timestamp_counter,
        task_thunks,
        run_parallel,
        print,
        text_functions,
        text_temporaries,
        text_hash,
        text_order,
        text_from_bytes,
        keep_value,
        gpu_run,
        gpu_draw,
        gpu_host_access,
        region_partition,
        dma_allocate,
        dma_release,
        port_read,
        port_write,
        system_functions,
        screen_functions,
        audio_functions,
        network_functions,
        timestamp_counter_frequency,
        processor_features,
        pause_processor,
        texts,
        constant_arrays: HashMap::new(),
    })
}

/// Кого вызывает `call`: известную функцию или функцию-значение.
#[derive(Clone, Copy)]
enum Callee {
    Direct(FunctionId),
    Indirect(ValueId),
}

struct Translator<'a, 'b> {
    builder: FunctionBuilder<'b>,
    /// Место в тексте команды, которая переводится сейчас.
    position: Option<intermediate_representation::SourcePosition>,
    /// Места остановок всей программы (номер места — его номер здесь плюс один).
    trap_sites: Vec<intermediate_representation::SourcePosition>,
    module: &'a Module,
    layout: &'a DataLayout,
    function: &'a Function,
    frontend: TargetFrontendConfig,
    pointer: types::Type,
    /// Значение машинного кода для каждого значения IR (у `unit` его нет).
    values: HashMap<ValueId, Value>,
    blocks: Vec<MachineBlock>,
    /// Место в памяти для каждого составного параметра блока.
    aggregate_parameter_slots: HashMap<ValueId, cranelift_codegen::ir::StackSlot>,
    external: ExternalFunctions,
    /// Куда писать составной результат функции.
    return_pointer: Option<Value>,
    /// Адрес элементов и их число для каждой ручки массива, прочитанные сразу, где ручка
    /// появилась. Значение SSA не меняется, поэтому прочитанное верно везде, где оно видно;
    /// так цикл по массиву не перечитывает ручку на каждом шаге (а генератор кода не может
    /// убрать эти чтения сам: запись в элемент, по его мнению, могла изменить ручку).
    array_parts: HashMap<ValueId, (Value, Value)>,
}

/// Порядок мест при смене вида вектора (`f32x4` ↔ `i64x2`): как в памяти x86-64.
fn lane_order() -> MemFlagsData {
    MemFlagsData::new().with_endianness(Endianness::Little)
}

fn memory_flags() -> MemFlagsData {
    // Обращения к своей памяти функции и к местам, адрес которых проверен: без ловушек.
    MemFlagsData::new().with_notrap()
}

impl Translator<'_, '_> {
    // ----- Общие помощники -----

    fn value(&self, value: ValueId) -> TranslationResult<Value> {
        self.values
            .get(&value)
            .copied()
            .ok_or_else(|| format!("v{} has no machine value", value.0))
    }

    fn ir_type(&self, value: ValueId) -> &IrType {
        self.function.value_type(value)
    }

    fn machine_type_of(&self, value_type: &IrType) -> TranslationResult<types::Type> {
        machine_type(value_type, self.pointer).ok_or_else(|| "a value of type `unit`".to_string())
    }

    fn integer_constant(&mut self, machine: types::Type, value: i128) -> Value {
        // Imm64 хранит 64 бита: числа без знака больше i64::MAX записываются тем же битовым видом.
        self.builder.ins().iconst(machine, value as i64)
    }

    fn size_and_alignment(&self, value_type: &IrType) -> (u64, u64) {
        let layout = self.layout.layout_of(value_type);
        (layout.size, layout.alignment)
    }

    /// Таблица адресов аргументов для среды выполнения (`GPU_RUN_NAME`): составные значения
    /// и адреса — сами по себе адреса; числа, векторы и `boolean` — копия в стеке.
    fn argument_table(&mut self, arguments: &[ValueId]) -> TranslationResult<Value> {
        let table_size = (8 * arguments.len()).max(8) as u32;
        let table = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            table_size,
            3,
        ));
        let table_address = self.builder.ins().stack_addr(self.pointer, table, 0);
        for (position, argument) in arguments.iter().enumerate() {
            let argument_type = self.ir_type(*argument).clone();
            let value = self.value(*argument)?;
            let address =
                if is_aggregate(&argument_type) || matches!(argument_type, IrType::Pointer(_)) {
                    value
                } else {
                    let slot = self.new_slot(&argument_type);
                    self.store_value(slot, 0, value, &argument_type);
                    slot
                };
            self.builder.ins().store(
                memory_flags(),
                address,
                table_address,
                (8 * position) as i32,
            );
        }
        Ok(table_address)
    }

    /// Новое место в памяти функции; возвращает его адрес.
    fn new_slot(&mut self, value_type: &IrType) -> Value {
        let slot = self.create_slot(value_type);
        self.builder.ins().stack_addr(self.pointer, slot, 0)
    }

    fn create_slot(&mut self, value_type: &IrType) -> cranelift_codegen::ir::StackSlot {
        let (size, alignment) = self.size_and_alignment(value_type);
        let size = u32::try_from(size.max(1)).expect("значение помещается в память функции");
        let alignment_shift = alignment.max(1).trailing_zeros() as u8;
        self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            size,
            alignment_shift,
        ))
    }

    fn copy_memory(&mut self, destination: Value, source: Value, value_type: &IrType) {
        let (size, alignment) = self.size_and_alignment(value_type);
        let alignment = u8::try_from(alignment.min(128)).unwrap_or(8);
        self.builder.emit_small_memory_copy(
            self.frontend,
            destination,
            source,
            size,
            alignment,
            alignment,
            true,
            memory_flags(),
        );
    }

    /// Пишет значение типа `value_type` по адресу `address + offset`.
    fn store_value(&mut self, address: Value, offset: u64, value: Value, value_type: &IrType) {
        if matches!(value_type, IrType::Vector(2 | 3)) {
            // `vector2` занимает в памяти 8 байт: пишутся два младших числа регистра.
            // `vector3` — 12 байт (хвост может быть следующим полем, std430): ещё третье.
            let wide = self
                .builder
                .ins()
                .bitcast(types::I64X2, lane_order(), value);
            let low = self.builder.ins().extractlane(wide, 0);
            self.builder
                .ins()
                .store(memory_flags(), low, address, offset as i32);
            if *value_type == IrType::Vector(3) {
                let third = self.builder.ins().extractlane(value, 2);
                self.builder
                    .ins()
                    .store(memory_flags(), third, address, offset as i32 + 8);
            }
            return;
        }
        if is_aggregate(value_type) {
            let destination = self.offset_address(address, offset);
            self.copy_memory(destination, value, value_type);
        } else {
            self.builder
                .ins()
                .store(memory_flags(), value, address, offset as i32);
        }
    }

    /// Читает значение: простое — в регистр, составное — адрес внутри `address`.
    fn read_value(
        &mut self,
        address: Value,
        offset: u64,
        value_type: &IrType,
    ) -> TranslationResult<Value> {
        if is_aggregate(value_type) {
            return Ok(self.offset_address(address, offset));
        }
        if matches!(value_type, IrType::Vector(2 | 3)) {
            let low = self
                .builder
                .ins()
                .load(types::I64, memory_flags(), address, offset as i32);
            let wide = self.builder.ins().scalar_to_vector(types::I64X2, low);
            let vector = self.builder.ins().bitcast(types::F32X4, lane_order(), wide);
            if *value_type == IrType::Vector(2) {
                return Ok(vector);
            }
            // `vector3`: третье число — отдельно, четвёртое — ноль (за 12 байтами — чужое).
            let third =
                self.builder
                    .ins()
                    .load(types::F32, memory_flags(), address, offset as i32 + 8);
            return Ok(self.builder.ins().insertlane(vector, third, 2));
        }
        let machine = self.machine_type_of(value_type)?;
        Ok(self
            .builder
            .ins()
            .load(machine, memory_flags(), address, offset as i32))
    }

    fn offset_address(&mut self, address: Value, offset: u64) -> Value {
        if offset == 0 {
            return address;
        }
        let offset = self.integer_constant(self.pointer, i128::from(offset));
        self.builder.ins().iadd(address, offset)
    }

    /// Вызывает обработчик остановки; блок после этого завершён.
    fn emit_trap(&mut self, trap: RuntimeTrap) {
        let code = self.builder.ins().iconst(types::I32, trap as i64);
        // Номер места остановки: по нему обработчик скажет, где в тексте она случилась.
        let site = match self.position {
            Some(position) => {
                self.trap_sites.push(position);
                i64::try_from(self.trap_sites.len()).unwrap_or(0)
            }
            None => 0,
        };
        let site = self.builder.ins().iconst(types::I32, site);
        // Указатель кадра: от него обработчик пройдёт по цепочке вызовов.
        let frame = self.builder.ins().get_frame_pointer(self.pointer);
        self.builder
            .ins()
            .call(self.external.trap_handler, &[code, site, frame]);
        self.builder.ins().trap(TrapCode::unwrap_user(1));
    }

    /// Если `condition` истинно — остановка; иначе выполнение продолжается.
    fn trap_if(&mut self, condition: Value, trap: RuntimeTrap) {
        let trap_block = self.builder.create_block();
        let continue_block = self.builder.create_block();
        self.builder.set_cold_block(trap_block);
        self.builder
            .ins()
            .brif(condition, trap_block, &[], continue_block, &[]);
        self.builder.switch_to_block(trap_block);
        self.emit_trap(trap);
        self.builder.switch_to_block(continue_block);
    }

    // ----- Функция и блоки -----

    fn translate(&mut self) -> TranslationResult<()> {
        let function = self.function;
        self.blocks = function
            .blocks
            .iter()
            .map(|_| self.builder.create_block())
            .collect();
        let entry = self.blocks[0];
        self.builder.append_block_params_for_function_params(entry);
        let mut parameters = self.builder.block_params(entry).to_vec().into_iter();
        let returns_in_registers =
            register_fields(self.module, self.layout, &function.return_type).is_some();
        if is_aggregate(&function.return_type) && !returns_in_registers {
            self.return_pointer = parameters.next();
        }
        // Маленькая структура пришла полями в регистрах: внутри функции она снова лежит в
        // своём месте памяти, как любое составное значение (запись полей — в начале входа).
        self.builder.switch_to_block(entry);
        for parameter in &function.parameters {
            let parameter_type = function.value_type(*parameter).clone();
            if let Some(fields) = register_fields(self.module, self.layout, &parameter_type) {
                let address = self.new_slot(&parameter_type);
                for (offset, field_type) in fields {
                    let field = parameters
                        .next()
                        .ok_or_else(|| "the signature has too few parameters".to_string())?;
                    self.store_value(address, offset, field, &field_type);
                }
                self.values.insert(*parameter, address);
                continue;
            }
            if machine_type(function.value_type(*parameter), self.pointer).is_some() {
                let value = parameters
                    .next()
                    .ok_or_else(|| "the signature has too few parameters".to_string())?;
                self.values.insert(*parameter, value);
            }
        }
        // Параметры остальных блоков: простые — параметры блока Cranelift, составные — места.
        for (index, block) in function.blocks.iter().enumerate().skip(1) {
            for parameter in &block.parameters {
                let parameter_type = function.value_type(*parameter).clone();
                if is_aggregate(&parameter_type) {
                    let slot = self.create_slot(&parameter_type);
                    self.aggregate_parameter_slots.insert(*parameter, slot);
                } else if let Some(machine) = machine_type(&parameter_type, self.pointer) {
                    let value = self.builder.append_block_param(self.blocks[index], machine);
                    self.values.insert(*parameter, value);
                }
            }
        }

        for (index, block) in function.blocks.iter().enumerate() {
            // Во вход уже перешли выше (там записаны поля параметров-структур).
            if index != 0 {
                self.builder.switch_to_block(self.blocks[index]);
            }
            for parameter in &block.parameters {
                if let Some(slot) = self.aggregate_parameter_slots.get(parameter).copied() {
                    let address = self.builder.ins().stack_addr(self.pointer, slot, 0);
                    self.values.insert(*parameter, address);
                }
                if let Some(handle) = self.values.get(parameter).copied() {
                    self.remember_array_parts(*parameter, handle);
                }
            }
            for instruction in &block.instructions {
                if instruction.position.is_some() {
                    self.position = instruction.position;
                }
                // Вызов помечается номером своего места: по адресу возврата обработчик
                // остановки найдёт, откуда вызвана функция (цепочка вызовов).
                let is_call = matches!(
                    instruction.operation,
                    Operation::Call { .. } | Operation::CallIndirect { .. }
                );
                match self.position {
                    Some(position) if is_call => {
                        self.trap_sites.push(position);
                        let site = u32::try_from(self.trap_sites.len()).unwrap_or(0);
                        self.builder
                            .set_srcloc(cranelift_codegen::ir::SourceLoc::new(site));
                    }
                    _ => self
                        .builder
                        .set_srcloc(cranelift_codegen::ir::SourceLoc::default()),
                }
                self.translate_operation(instruction.result, &instruction.operation)?;
            }
            self.builder
                .set_srcloc(cranelift_codegen::ir::SourceLoc::default());
            if block.position.is_some() {
                self.position = block.position;
            }
            self.translate_terminator(&block.terminator)?;
        }
        Ok(())
    }

    fn translate_terminator(&mut self, terminator: &Terminator) -> TranslationResult<()> {
        match terminator {
            Terminator::Jump { target, arguments } => self.translate_jump(*target, arguments)?,
            Terminator::Branch {
                condition,
                if_true,
                if_false,
            } => {
                let condition = self.value(*condition)?;
                let (if_true, if_false) = (self.blocks[if_true.0], self.blocks[if_false.0]);
                self.builder
                    .ins()
                    .brif(condition, if_true, &[], if_false, &[]);
            }
            Terminator::Return(value) => {
                let returned = match value {
                    Some(value) if self.values.contains_key(value) => {
                        let machine_value = self.value(*value)?;
                        let value_type = self.ir_type(*value).clone();
                        if let Some(fields) = register_fields(self.module, self.layout, &value_type)
                        {
                            let mut returned = Vec::new();
                            for (offset, field_type) in fields {
                                returned.push(self.read_value(
                                    machine_value,
                                    offset,
                                    &field_type,
                                )?);
                            }
                            self.builder.ins().return_(&returned);
                            return Ok(());
                        }
                        match self.return_pointer {
                            Some(destination) => {
                                let value_type = self.ir_type(*value).clone();
                                self.copy_memory(destination, machine_value, &value_type);
                                Vec::new()
                            }
                            None => vec![machine_value],
                        }
                    }
                    _ => Vec::new(),
                };
                self.builder.ins().return_(&returned);
            }
            Terminator::Unreachable => self.emit_trap(RuntimeTrap::UnreachableReached),
            Terminator::Trap(IrTrapCode::IterationLimitExceeded) => {
                self.emit_trap(RuntimeTrap::IterationLimitExceeded);
            }
            Terminator::Trap(IrTrapCode::BitFieldOverflow) => {
                self.emit_trap(RuntimeTrap::BitFieldOverflow);
            }
            Terminator::Trap(IrTrapCode::ExpectationFailed) => {
                self.emit_trap(RuntimeTrap::ExpectationFailed);
            }
            Terminator::Trap(IrTrapCode::PointOutsideTexture) => {
                self.emit_trap(RuntimeTrap::PointOutsideTexture);
            }
            Terminator::Trap(IrTrapCode::DeviceAccessOutOfBounds) => {
                self.emit_trap(RuntimeTrap::DeviceAccessOutOfBounds);
            }
            Terminator::Trap(IrTrapCode::RegionFull) => {
                self.emit_trap(RuntimeTrap::RegionFull);
            }
            Terminator::Trap(IrTrapCode::SplitLengthsDiffer) => {
                self.emit_trap(RuntimeTrap::SplitLengthsDiffer);
            }
        }
        Ok(())
    }

    /// Переход с аргументами. Составные копируются в места параметров через промежуточные
    /// места: иначе `jump b(y, x)` записал бы новое `x` раньше, чем прочитал старое.
    fn translate_jump(&mut self, target: BlockId, arguments: &[ValueId]) -> TranslationResult<()> {
        let parameters = self.function.blocks[target.0].parameters.clone();
        let mut machine_arguments = Vec::new();
        let mut aggregate_copies = Vec::new();
        for (argument, parameter) in arguments.iter().zip(&parameters) {
            if let Some(slot) = self.aggregate_parameter_slots.get(parameter).copied() {
                let value_type = self.ir_type(*parameter).clone();
                let source = self.value(*argument)?;
                let temporary = self.new_slot(&value_type);
                self.copy_memory(temporary, source, &value_type);
                aggregate_copies.push((slot, temporary, value_type));
            } else if self.values.contains_key(parameter) {
                machine_arguments.push(BlockArg::Value(self.value(*argument)?));
            }
        }
        for (slot, temporary, value_type) in aggregate_copies {
            let destination = self.builder.ins().stack_addr(self.pointer, slot, 0);
            self.copy_memory(destination, temporary, &value_type);
        }
        self.builder
            .ins()
            .jump(self.blocks[target.0], &machine_arguments);
        Ok(())
    }

    // ----- Команды -----

    fn translate_operation(
        &mut self,
        result: ValueId,
        operation: &Operation,
    ) -> TranslationResult<()> {
        let result_type = self.ir_type(result).clone();
        let value = match operation {
            Operation::Constant(constant) => self.translate_constant(constant, &result_type)?,
            // Отладочная отметка (`flick trace`): её записывает только интерпретатор,
            // машинный код исполняет программу без неё — вывод тот же.
            Operation::Trace { .. } => None,
            // Заголовок региона: `[адрес памяти, занято, ёмкость]`.
            Operation::RegionMark { region } => {
                let header = self.value(*region)?;
                Some(
                    self.builder
                        .ins()
                        .load(types::I64, memory_flags(), header, 8),
                )
            }
            Operation::RegionRewind { region, mark } => {
                let header = self.value(*region)?;
                let mark = self.value(*mark)?;
                self.builder.ins().store(memory_flags(), mark, header, 8);
                None
            }
            Operation::ReadBytes {
                array,
                index,
                width,
                big_endian,
            } => {
                let address = self.byte_run_address(*array, *index, *width)?;
                let machine = Self::bytes_type(*width);
                // Невыровненное чтение: на x86-64 — одна команда `mov`.
                let loaded =
                    self.builder
                        .ins()
                        .load(machine, MemFlagsData::new().with_notrap(), address, 0);
                Some(if *big_endian {
                    self.builder.ins().bswap(loaded)
                } else {
                    loaded
                })
            }
            Operation::WriteBytes {
                array,
                index,
                value,
                width,
                big_endian,
            } => {
                let address = self.byte_run_address(*array, *index, *width)?;
                let value = self.value(*value)?;
                let value = if *big_endian {
                    self.builder.ins().bswap(value)
                } else {
                    value
                };
                self.builder
                    .ins()
                    .store(MemFlagsData::new().with_notrap(), value, address, 0);
                None
            }
            Operation::Select {
                condition,
                if_true,
                if_false,
            } => {
                let condition = self.value(*condition)?;
                let if_true = self.value(*if_true)?;
                let if_false = self.value(*if_false)?;
                Some(self.builder.ins().select(condition, if_true, if_false))
            }
            Operation::Unary { operator, operand } => {
                Some(self.translate_unary(*operator, *operand, &result_type)?)
            }
            Operation::Binary {
                operator,
                mode,
                left,
                right,
            } => Some(self.translate_binary(*operator, *mode, *left, *right, &result_type)?),
            Operation::Compare {
                comparison,
                left,
                right,
            } => Some(self.translate_compare(*comparison, *left, *right)?),
            Operation::Convert { value, mode } => {
                Some(self.translate_conversion(*value, *mode, &result_type)?)
            }
            Operation::MakeStruct { layout, fields } => {
                let address = self.new_slot(&result_type);
                let placement = self.layout.structs[layout.0].clone();
                let field_types: Vec<IrType> = self.module.structs[layout.0]
                    .fields
                    .iter()
                    .map(|(_, field_type)| field_type.clone())
                    .collect();
                for ((field, offset), field_type) in fields
                    .iter()
                    .zip(&placement.field_offsets)
                    .zip(&field_types)
                {
                    if let Some(value) = self.values.get(field).copied() {
                        self.store_value(address, *offset, value, field_type);
                    }
                }
                Some(address)
            }
            Operation::ExtractField { value, field } => {
                let IrType::Struct(layout) = self.ir_type(*value).clone() else {
                    return Err("`field` of a value that is not a struct".to_string());
                };
                let offset = self.layout.structs[layout.0].field_offsets[*field];
                let address = self.value(*value)?;
                Some(self.read_value(address, offset, &result_type)?)
            }
            Operation::MakeVariant {
                layout,
                variant,
                payload,
            } => {
                let payload: Vec<Value> = payload
                    .iter()
                    .map(|value| self.value(*value))
                    .collect::<TranslationResult<_>>()?;
                Some(self.make_variant(*layout, *variant, &payload))
            }
            Operation::VariantTag { value } => {
                let IrType::Enum(layout) = self.ir_type(*value).clone() else {
                    return Err("`tag` of a value that is not an enum".to_string());
                };
                let address = self.value(*value)?;
                Some(self.load_tag(layout, address))
            }
            Operation::ExtractVariantField {
                value,
                variant,
                field,
            } => {
                let IrType::Enum(layout) = self.ir_type(*value).clone() else {
                    return Err("`variant_field` of a value that is not an enum".to_string());
                };
                let offset = self.layout.enums[layout.0].variant_field_offsets[*variant][*field];
                let address = self.value(*value)?;
                Some(self.read_value(address, offset, &result_type)?)
            }
            Operation::StackSlot { slot_type } => Some(self.new_slot(slot_type)),
            Operation::Load { pointer } => {
                let address = self.value(*pointer)?;
                if is_aggregate(&result_type) {
                    // Снимок: место, на которое указывает адрес, может измениться позже.
                    let copy = self.new_slot(&result_type);
                    self.copy_memory(copy, address, &result_type);
                    Some(copy)
                } else if result_type == IrType::Unit {
                    None
                } else {
                    Some(self.read_value(address, 0, &result_type)?)
                }
            }
            Operation::Store { pointer, value } => {
                if let Some(machine_value) = self.values.get(value).copied() {
                    let address = self.value(*pointer)?;
                    let value_type = self.ir_type(*value).clone();
                    self.store_value(address, 0, machine_value, &value_type);
                }
                None
            }
            Operation::FieldAddress { pointer, field } => {
                let Some(IrType::Struct(layout)) = self.ir_type(*pointer).pointee().cloned() else {
                    return Err("`field_address` of a pointer that is not to a struct".to_string());
                };
                let offset = self.layout.structs[layout.0].field_offsets[*field];
                let address = self.value(*pointer)?;
                Some(self.offset_address(address, offset))
            }
            Operation::ArrayCount { array } => Some(self.array_parts_of(*array)?.1),
            Operation::ArrayElementAddress { array, index } => {
                let IrType::Array(element_type) = self.ir_type(*array).clone() else {
                    return Err("`element_address` of a value that is not an array".to_string());
                };
                let (data, count) = self.array_parts_of(*array)?;
                let index = self.value(*index)?;
                let is_outside =
                    self.builder
                        .ins()
                        .icmp(IntCC::UnsignedGreaterThanOrEqual, index, count);
                self.trap_if(is_outside, RuntimeTrap::IndexOutOfBounds);
                let (element_size, _) = self.size_and_alignment(&element_type);
                let element_size = self.integer_constant(self.pointer, i128::from(element_size));
                let offset = self.builder.ins().imul(index, element_size);
                Some(self.builder.ins().iadd(data, offset))
            }
            Operation::ArrayElementAddressInside { array, index } => {
                let IrType::Array(element_type) = self.ir_type(*array).clone() else {
                    return Err("`element_address` of a value that is not an array".to_string());
                };
                let (data, _) = self.array_parts_of(*array)?;
                let index = self.value(*index)?;
                let (element_size, _) = self.size_and_alignment(&element_type);
                let element_size = self.integer_constant(self.pointer, i128::from(element_size));
                let offset = self.builder.ins().imul(index, element_size);
                Some(self.builder.ins().iadd(data, offset))
            }
            Operation::Call {
                function,
                arguments,
            } => self.translate_call(Callee::Direct(*function), arguments, &result_type)?,
            Operation::CallIndirect { callee, arguments } => {
                self.translate_call(Callee::Indirect(*callee), arguments, &result_type)?
            }
            Operation::PointerCast { pointer } => Some(self.value(*pointer)?),
            Operation::DmaAllocate { byte_count, result } => {
                let allocate = self
                    .external
                    .dma_allocate
                    .ok_or("the device memory is not declared")?;
                let byte_count = self.value(*byte_count)?;
                let call = self.builder.ins().call(allocate, &[byte_count]);
                let address = self.builder.inst_results(call)[0];
                let succeeded = self.builder.ins().icmp_imm_u(IntCC::NotEqual, address, 0);
                let ok_index = self.variant_index(*result, "Ok")?;
                let error_index = self.variant_index(*result, "Error")?;
                let IrType::Enum(memory_error) =
                    self.module.enums[result.0].variants[error_index].payload[0]
                else {
                    return Err("`MemoryError` is missing".to_string());
                };
                let region_full_index = self.variant_index(memory_error, "RegionFull")?;
                let region_full = self.make_variant(memory_error, region_full_index, &[]);
                let ok_value = self.make_variant(*result, ok_index, &[address]);
                let error_value = self.make_variant(*result, error_index, &[region_full]);
                Some(self.builder.ins().select(succeeded, ok_value, error_value))
            }
            Operation::PortRead { port } => {
                let read = self
                    .external
                    .port_read
                    .ok_or("the port read is not declared")?;
                let port = self.value(*port)?;
                let call = self.builder.ins().call(read, &[port]);
                let wide = self.builder.inst_results(call)[0];
                let machine = self.machine_type_of(&result_type)?;
                Some(if machine == types::I64 {
                    wide
                } else {
                    self.builder.ins().ireduce(machine, wide)
                })
            }
            Operation::FileRead {
                region,
                path,
                contents,
                result,
            } => {
                let [read, ..] = self.system_functions()?;
                let region = self.value(*region)?;
                let (path_address, path_count) = self.array_parts_of(*path)?;
                let as_text = self.integer_constant(types::I8, i128::from(contents.number()));
                let contents = self.new_slot(&IrType::Text);
                let call = self
                    .builder
                    .ins()
                    .call(read, &[region, path_address, path_count, as_text, contents]);
                let status = self.builder.inst_results(call)[0];
                Some(self.file_result(*result, status, Some(contents))?)
            }
            Operation::FileWrite { path, data, result } => {
                let [_, write, ..] = self.system_functions()?;
                let (path_address, path_count) = self.array_parts_of(*path)?;
                let (data_address, data_count) = self.array_parts_of(*data)?;
                let call = self
                    .builder
                    .ins()
                    .call(write, &[path_address, path_count, data_address, data_count]);
                let status = self.builder.inst_results(call)[0];
                Some(self.file_result(*result, status, None)?)
            }
            Operation::FileExists { path, folder } => {
                let [_, _, exists, ..] = self.system_functions()?;
                let (path_address, path_count) = self.array_parts_of(*path)?;
                let folder = self.integer_constant(types::I8, i128::from(*folder));
                let call = self
                    .builder
                    .ins()
                    .call(exists, &[path_address, path_count, folder]);
                Some(self.builder.inst_results(call)[0])
            }
            Operation::FileChange {
                change,
                path,
                other,
                result,
            } => {
                let [_, _, _, file_change, ..] = self.system_functions()?;
                let (path_address, path_count) = self.array_parts_of(*path)?;
                let (other_address, other_count) = match other {
                    Some(other) => self.array_parts_of(*other)?,
                    None => (path_address, path_count),
                };
                let change = self.integer_constant(types::I8, i128::from(change.number()));
                let call = self.builder.ins().call(
                    file_change,
                    &[change, path_address, path_count, other_address, other_count],
                );
                let status = self.builder.inst_results(call)[0];
                Some(self.file_result(*result, status, None)?)
            }
            Operation::Screen {
                request,
                arguments,
                result,
            } => self.translate_screen(*request, arguments, *result)?,
            Operation::Audio {
                request,
                arguments,
                result,
            } => self.translate_audio(*request, arguments, *result)?,
            Operation::Network { request, arguments } => {
                self.translate_network(*request, arguments)?
            }
            Operation::ClockRead { reading } => {
                let [.., clock_read, _] = self.system_functions()?;
                let number = self
                    .builder
                    .ins()
                    .iconst(types::I8, i64::from(reading.number()));
                let call = self.builder.ins().call(clock_read, &[number]);
                let reading_value = self.builder.inst_results(call)[0];
                // Сдвиг местного времени — `int32`; среда отдаёт все показания в 64 битах.
                Some(match reading {
                    intermediate_representation::ClockReading::LocalOffset => {
                        self.builder.ins().ireduce(types::I32, reading_value)
                    }
                    _ => reading_value,
                })
            }
            Operation::GpuRun {
                kernel,
                counts,
                arguments,
            } => {
                let gpu_run = self.external.gpu_run.ok_or("`gpu_run` is not declared")?;
                let table_address = self.argument_table(arguments)?;
                let kernel = self.builder.ins().iconst(types::I64, kernel.0 as i64);
                let mut call_arguments = vec![kernel];
                for count in counts {
                    call_arguments.push(self.value(*count)?);
                }
                call_arguments.push(table_address);
                let call = self.builder.ins().call(gpu_run, &call_arguments);
                Some(self.builder.inst_results(call)[0])
            }
            Operation::GpuDraw {
                vertex,
                fragment,
                has_depth,
                float_target,
                indexed,
                arguments,
            } => {
                let gpu_draw = self.external.gpu_draw.ok_or("`gpu_draw` is not declared")?;
                let table_address = self.argument_table(arguments)?;
                let vertex = self.builder.ins().iconst(types::I64, vertex.0 as i64);
                let fragment = self.builder.ins().iconst(types::I64, fragment.0 as i64);
                // Настройки одним байтом: бит 0 — буфер глубины, бит 1 — дробная цель, бит 2 —
                // вершины по номерам.
                let settings = i64::from(*has_depth)
                    | (i64::from(*float_target) << 1)
                    | (i64::from(*indexed) << 2);
                let has_depth = self.builder.ins().iconst(types::I8, settings);
                let call = self
                    .builder
                    .ins()
                    .call(gpu_draw, &[vertex, fragment, has_depth, table_address]);
                Some(self.builder.inst_results(call)[0])
            }
            Operation::GpuHostAccess { texels, mode } => {
                let access = self
                    .external
                    .gpu_host_access
                    .ok_or("`gpu_host_access` is not declared")?;
                let IrType::Array(element_type) = self.ir_type(*texels).clone() else {
                    return Err("`gpu_host_access` of a value that is not an array".to_string());
                };
                let (element_size, _) = self.size_and_alignment(&element_type);
                let (data, count) = self.array_parts_of(*texels)?;
                let length = self.builder.ins().imul_imm_u(count, element_size as i64);
                let mode = self
                    .builder
                    .ins()
                    .iconst(types::I32, i64::from(mode.number()));
                let call = self.builder.ins().call(access, &[data, length, mode]);
                Some(self.builder.inst_results(call)[0])
            }
            Operation::ClockSleep { microseconds } => {
                let [.., sleep] = self.system_functions()?;
                let microseconds = self.value(*microseconds)?;
                self.builder.ins().call(sleep, &[microseconds]);
                None
            }
            Operation::PortWrite { port, value } => {
                let write = self
                    .external
                    .port_write
                    .ok_or("the port write is not declared")?;
                let port = self.value(*port)?;
                let value = self.value(*value)?;
                let wide = self.builder.ins().uextend(types::I64, value);
                self.builder.ins().call(write, &[port, wide]);
                None
            }
            Operation::DmaRelease { address } => {
                let release = self
                    .external
                    .dma_release
                    .ok_or("the device memory is not declared")?;
                let address = self.value(*address)?;
                self.builder.ins().call(release, &[address]);
                None
            }
            Operation::RegionPartition {
                region,
                capacity,
                result,
            } => {
                let partition = self
                    .external
                    .region_partition
                    .ok_or("the region partition is not declared")?;
                let region = self.value(*region)?;
                let capacity = self.value(*capacity)?;
                // Адрес заголовка раздела пишется в место функции.
                let handle = self.new_slot(&IrType::Pointer(Box::new(IrType::Unit)));
                let call = self
                    .builder
                    .ins()
                    .call(partition, &[region, capacity, handle]);
                let succeeded = self.builder.inst_results(call)[0];
                let header = self
                    .builder
                    .ins()
                    .load(self.pointer, memory_flags(), handle, 0);
                let ok_index = self.variant_index(*result, "Ok")?;
                let error_index = self.variant_index(*result, "Error")?;
                let IrType::Enum(memory_error) =
                    self.module.enums[result.0].variants[error_index].payload[0]
                else {
                    return Err("`MemoryError` is missing".to_string());
                };
                let region_full_index = self.variant_index(memory_error, "RegionFull")?;
                let region_full = self.make_variant(memory_error, region_full_index, &[]);
                let ok_value = self.make_variant(*result, ok_index, &[header]);
                let error_value = self.make_variant(*result, error_index, &[region_full]);
                Some(self.builder.ins().select(succeeded, ok_value, error_value))
            }
            Operation::FunctionAddress { function } => {
                let reference = self.external.callees[function];
                Some(self.builder.ins().func_addr(self.pointer, reference))
            }
            Operation::Math {
                function,
                arguments,
            } => Some(self.translate_math(*function, arguments)?),
            Operation::Parallel { calls } => {
                self.translate_parallel(calls)?;
                None
            }
            Operation::Print {
                value,
                fraction_digits,
                newline,
            } => {
                self.translate_print(*value, *fraction_digits, *newline)?;
                None
            }
            Operation::TextByteCount { text } => {
                let handle = self.value(*text)?;
                Some(
                    self.builder
                        .ins()
                        .load(types::I64, memory_flags(), handle, 8),
                )
            }
            Operation::TextHash { text } => {
                let hash = self
                    .external
                    .text_hash
                    .ok_or("the text hash is not declared")?;
                let handle = self.value(*text)?;
                let address = self
                    .builder
                    .ins()
                    .load(self.pointer, memory_flags(), handle, 0);
                let count = self
                    .builder
                    .ins()
                    .load(types::I64, memory_flags(), handle, 8);
                let call = self.builder.ins().call(hash, &[address, count]);
                Some(self.builder.inst_results(call)[0])
            }
            Operation::TextPart { text, start, end } => {
                Some(self.translate_text_part(*text, *start, *end)?)
            }
            // Ручка текста и ручка массива устроены одинаково: `[адрес, число байтов]`.
            Operation::TextBytes { text } => Some(self.value(*text)?),
            Operation::TextFromBytes {
                region,
                bytes,
                result,
            } => {
                let from_bytes = self
                    .external
                    .text_from_bytes
                    .ok_or("the text from bytes is not declared")?;
                let region = self.value(*region)?;
                let (address, count) = self.array_parts_of(*bytes)?;
                let new_text = self.new_slot(&IrType::Text);
                let call = self
                    .builder
                    .ins()
                    .call(from_bytes, &[region, address, count, new_text]);
                let status = self.builder.inst_results(call)[0];
                Some(self.text_from_bytes_result(*result, status, new_text)?)
            }
            Operation::TextConcatenate {
                region,
                first,
                second,
                result,
            } => {
                let [concatenate, _, _] = self
                    .external
                    .text_functions
                    .ok_or("the text functions are not declared")?;
                let region = self.value(*region)?;
                let mut arguments = vec![region];
                for text in [*first, *second] {
                    let handle = self.value(text)?;
                    arguments.push(self.builder.ins().load(
                        self.pointer,
                        memory_flags(),
                        handle,
                        0,
                    ));
                    arguments.push(
                        self.builder
                            .ins()
                            .load(types::I64, memory_flags(), handle, 8),
                    );
                }
                let new_text = self.new_slot(&IrType::Text);
                arguments.push(new_text);
                let call = self.builder.ins().call(concatenate, &arguments);
                let succeeded = self.builder.inst_results(call)[0];
                Some(self.text_result(*result, succeeded, new_text)?)
            }
            Operation::TextFormat {
                region,
                values,
                fraction_digits,
                result,
            } => Some(self.translate_text_format(*region, values, fraction_digits, *result)?),
            Operation::TextTemporaryMark => {
                let [mark, _] = self
                    .external
                    .text_temporaries
                    .ok_or("the temporary texts are not declared")?;
                let call = self.builder.ins().call(mark, &[]);
                Some(self.builder.inst_results(call)[0])
            }
            Operation::TextTemporary {
                values,
                fraction_digits,
            } => Some(self.translate_text_temporary(values, fraction_digits)?),
            Operation::TextTemporaryRelease { mark } => {
                let [_, release] = self
                    .external
                    .text_temporaries
                    .ok_or("the temporary texts are not declared")?;
                let mark = self.value(*mark)?;
                self.builder.ins().call(release, &[mark]);
                None
            }
            Operation::TextParse { text, result } => {
                Some(self.translate_text_parse(*text, *result)?)
            }
            // Регистры устройств: атомарные обращения. Cranelift не склеивает, не убирает и
            // не переставляет их (обычные загрузки он вправе объединить), а на x86-64 чтение —
            // обычная команда `mov`.
            Operation::InterruptEntry { .. } | Operation::InterruptEntryAddress { .. } => {
                return Err(
                    "interrupt entries are built only by our own code generator (run without `--cranelift`)"
                        .to_string(),
                );
            }
            Operation::Assembly { .. } => {
                return Err(
                    "`assembly` runs only in our own code generator (Cranelift cannot insert the commands; run without `--cranelift`)"
                        .to_string(),
                );
            }
            Operation::GroupTile { .. } | Operation::GroupShare { .. } => {
                return Err("group memory exists only on the GPU".to_string());
            }
            Operation::ReadTimestampCounter => {
                let function = self
                    .external
                    .read_timestamp_counter
                    .ok_or("the timestamp counter is not declared")?;
                let call = self.builder.ins().call(function, &[]);
                Some(self.builder.inst_results(call)[0])
            }
            Operation::ProcessorFeatures => {
                let function = self
                    .external
                    .processor_features
                    .ok_or("the processor features are not declared")?;
                let call = self.builder.ins().call(function, &[]);
                Some(self.builder.inst_results(call)[0])
            }
            Operation::TimestampCounterFrequency => {
                let function = self
                    .external
                    .timestamp_counter_frequency
                    .ok_or("the counter frequency is not declared")?;
                let call = self.builder.ins().call(function, &[]);
                Some(self.builder.inst_results(call)[0])
            }
            // Вызов, которого генератор кода не видит насквозь: значение должно быть вычислено.
            Operation::KeepValue { value } => {
                let function = self
                    .external
                    .keep_value
                    .ok_or("`Benchmark.Keep` is not declared")?;
                let machine_value = self.value(*value)?;
                let word = match self.ir_type(*value) {
                    IrType::Float32 => {
                        let bits = self.builder.ins().bitcast(
                            types::I32,
                            MemFlagsData::new(),
                            machine_value,
                        );
                        self.builder.ins().uextend(types::I64, bits)
                    }
                    IrType::Float64 => {
                        self.builder
                            .ins()
                            .bitcast(types::I64, MemFlagsData::new(), machine_value)
                    }
                    IrType::Integer(integer) if integer.bits == 64 => machine_value,
                    _ => self.builder.ins().uextend(types::I64, machine_value),
                };
                self.builder.ins().call(function, &[word]);
                None
            }
            Operation::MemoryBarrier => {
                self.builder.ins().fence();
                None
            }
            Operation::PauseProcessor => {
                let function = self
                    .external
                    .pause_processor
                    .ok_or("the processor pause is not declared")?;
                self.builder.ins().call(function, &[]);
                None
            }
            Operation::DeviceRead { address, offset } => {
                let address = self.value(*address)?;
                let address = self.offset_address(address, *offset);
                let machine = self.machine_type_of(&result_type)?;
                Some(
                    self.builder
                        .ins()
                        .atomic_load(machine, MemFlagsData::new(), address),
                )
            }
            Operation::DeviceWrite {
                address,
                offset,
                value,
            } => {
                let address = self.value(*address)?;
                let address = self.offset_address(address, *offset);
                let value = self.value(*value)?;
                self.builder
                    .ins()
                    .atomic_store(MemFlagsData::new(), value, address);
                None
            }
            Operation::MakeVector { lanes } => {
                let mut vector = None;
                for (index, lane) in lanes.iter().enumerate() {
                    let lane_value = self.value(*lane)?;
                    vector = Some(match vector {
                        // Остальные места нового вектора — нули.
                        None => self
                            .builder
                            .ins()
                            .scalar_to_vector(types::F32X4, lane_value),
                        Some(vector) => {
                            self.builder
                                .ins()
                                .insertlane(vector, lane_value, index as u8)
                        }
                    });
                }
                Some(vector.ok_or("a vector without numbers")?)
            }
            Operation::VectorLane { vector, lane } => {
                let vector = self.value(*vector)?;
                Some(self.builder.ins().extractlane(vector, *lane as u8))
            }
            Operation::ReplaceVectorLane {
                vector,
                lane,
                value,
            } => {
                let vector = self.value(*vector)?;
                let value = self.value(*value)?;
                Some(self.builder.ins().insertlane(vector, value, *lane as u8))
            }
            Operation::RegionCreate { capacity, for_gpu } => {
                let capacity = self.value(*capacity)?;
                let create = if *for_gpu {
                    self.external.gpu_region_create
                } else {
                    self.external.region_create
                }
                .ok_or("regions are not declared")?;
                let call = self.builder.ins().call(create, &[capacity]);
                Some(self.builder.inst_results(call)[0])
            }
            Operation::RegionRelease { region } => {
                let region = self.value(*region)?;
                let release = self
                    .external
                    .region_release
                    .ok_or("regions are not declared")?;
                self.builder.ins().call(release, &[region]);
                None
            }
            Operation::RegionAllocateArray {
                region,
                count,
                initial,
                result,
            } => {
                let element_type = self.ir_type(*initial).clone();
                let region = self.value(*region)?;
                let count = self.value(*count)?;
                let initial = self.value(*initial)?;
                Some(self.allocate_array_in_region(
                    region,
                    count,
                    ArrayFill::Repeat(initial),
                    &element_type,
                    *result,
                )?)
            }
            Operation::RegionCopyArray {
                region,
                array,
                result,
            } => {
                let IrType::Array(element_type) = self.ir_type(*array).clone() else {
                    return Err("`region_copy_array` of a value that is not an array".to_string());
                };
                let region = self.value(*region)?;
                let (data, count) = self.array_parts_of(*array)?;
                Some(self.allocate_array_in_region(
                    region,
                    count,
                    ArrayFill::CopyFrom(data),
                    &element_type,
                    *result,
                )?)
            }
            Operation::RegionGrowArray {
                region,
                array,
                count,
                initial,
                result,
            } => {
                let element_type = self.ir_type(*initial).clone();
                let region = self.value(*region)?;
                let (data, old_count) = self.array_parts_of(*array)?;
                let count = self.value(*count)?;
                let initial = self.value(*initial)?;
                Some(self.grow_array_in_region(
                    region,
                    data,
                    old_count,
                    count,
                    initial,
                    &element_type,
                    *result,
                )?)
            }
            Operation::ArraySlice { array, start, end } => {
                let IrType::Array(element_type) = self.ir_type(*array).clone() else {
                    return Err("`array_slice` of a value that is not an array".to_string());
                };
                let (data, count) = self.array_parts_of(*array)?;
                let start = self.value(*start)?;
                let end = self.value(*end)?;
                let reversed = self
                    .builder
                    .ins()
                    .icmp(IntCC::UnsignedGreaterThan, start, end);
                let too_long = self
                    .builder
                    .ins()
                    .icmp(IntCC::UnsignedGreaterThan, end, count);
                let is_outside = self.builder.ins().bor(reversed, too_long);
                self.trap_if(is_outside, RuntimeTrap::SliceOutOfBounds);
                let (element_size, _) = self.size_and_alignment(&element_type);
                let element_size = self.integer_constant(self.pointer, i128::from(element_size));
                let offset = self.builder.ins().imul(start, element_size);
                let slice_data = self.builder.ins().iadd(data, offset);
                let slice_count = self.builder.ins().isub(end, start);
                let handle = self.new_slot(&IrType::Array(element_type));
                self.builder
                    .ins()
                    .store(memory_flags(), slice_data, handle, 0);
                self.builder
                    .ins()
                    .store(memory_flags(), slice_count, handle, 8);
                Some(handle)
            }
            // Атомарные операции — с полным порядком памяти: на x86-64 это `lock`-команды и
            // `xchg`; более слабый порядок, который просил код, тоже соблюдён.
            Operation::AtomicLoad { pointer, .. } => {
                let address = self.value(*pointer)?;
                let machine = self.machine_type_of(&result_type)?;
                Some(
                    self.builder
                        .ins()
                        .atomic_load(machine, MemFlagsData::new(), address),
                )
            }
            Operation::AtomicStore {
                pointer,
                value,
                ordering,
            } => {
                let address = self.value(*pointer)?;
                let value = self.value(*value)?;
                // `atomic_store` Cranelift — всегда полный порядок: запись и `mfence` (десятки
                // тактов). На x86-64 обычная запись уже не переставляется с прошлыми чтениями
                // и записями (модель TSO) — это и есть `Release` (и `Relaxed`). Cranelift
                // сам записи тоже не переставляет: у них побочное действие.
                let needs_fence = !cfg!(target_arch = "x86_64")
                    || *ordering
                        == intermediate_representation::MemoryOrdering::SequentiallyConsistent;
                if needs_fence {
                    self.builder
                        .ins()
                        .atomic_store(MemFlagsData::new(), value, address);
                } else {
                    self.builder
                        .ins()
                        .store(MemFlagsData::new(), value, address, 0);
                }
                None
            }
            Operation::AtomicUpdate {
                pointer,
                operation,
                value,
                ..
            } => {
                let address = self.value(*pointer)?;
                let value = self.value(*value)?;
                let machine = self.machine_type_of(&result_type)?;
                let operation = match operation {
                    intermediate_representation::AtomicOperation::WrappingAdd => {
                        cranelift_codegen::ir::AtomicRmwOp::Add
                    }
                    intermediate_representation::AtomicOperation::WrappingSubtract => {
                        cranelift_codegen::ir::AtomicRmwOp::Sub
                    }
                    intermediate_representation::AtomicOperation::Exchange => {
                        cranelift_codegen::ir::AtomicRmwOp::Xchg
                    }
                    intermediate_representation::AtomicOperation::Minimum
                    | intermediate_representation::AtomicOperation::Maximum => {
                        let signed =
                            matches!(&result_type, IrType::Integer(integer) if integer.is_signed);
                        let is_minimum =
                            *operation == intermediate_representation::AtomicOperation::Minimum;
                        match (is_minimum, signed) {
                            (true, true) => cranelift_codegen::ir::AtomicRmwOp::Smin,
                            (true, false) => cranelift_codegen::ir::AtomicRmwOp::Umin,
                            (false, true) => cranelift_codegen::ir::AtomicRmwOp::Smax,
                            (false, false) => cranelift_codegen::ir::AtomicRmwOp::Umax,
                        }
                    }
                };
                Some(self.builder.ins().atomic_rmw(
                    machine,
                    MemFlagsData::new(),
                    operation,
                    address,
                    value,
                ))
            }
            Operation::AtomicCompareExchange {
                pointer,
                expected,
                desired,
            } => {
                let address = self.value(*pointer)?;
                let expected = self.value(*expected)?;
                let desired = self.value(*desired)?;
                Some(
                    self.builder
                        .ins()
                        .atomic_cas(MemFlagsData::new(), address, expected, desired),
                )
            }
            Operation::ConstantArray { elements } => {
                let data = *self
                    .external
                    .constant_arrays
                    .get(&result)
                    .ok_or("a constant array was not placed in data")?;
                let address = self.builder.ins().symbol_value(self.pointer, data);
                let count = self.integer_constant(types::I64, elements.len() as i128);
                let handle = self.new_slot(&result_type);
                self.builder.ins().store(memory_flags(), address, handle, 0);
                self.builder.ins().store(memory_flags(), count, handle, 8);
                Some(handle)
            }
        };
        if let Some(value) = value {
            self.values.insert(result, value);
            self.remember_array_parts(result, value);
        }
        Ok(())
    }

    /// Для ручки массива — сразу читает адрес элементов и их число (см. `array_parts`).
    fn remember_array_parts(&mut self, value: ValueId, handle: Value) {
        if !matches!(self.ir_type(value), IrType::Array(_)) {
            return;
        }
        let data = self
            .builder
            .ins()
            .load(self.pointer, memory_flags(), handle, 0);
        let count = self
            .builder
            .ins()
            .load(types::I64, memory_flags(), handle, 8);
        self.array_parts.insert(value, (data, count));
    }

    /// Адрес элементов и число элементов массива.
    /// Адрес первого из `width` байтов массива; остановка, если хоть один за концом
    /// (`index > count − width`, без переполнения при `count < width`).
    fn byte_run_address(
        &mut self,
        array: ValueId,
        index: ValueId,
        width: u8,
    ) -> TranslationResult<Value> {
        let (data, count) = self.array_parts_of(array)?;
        let index = self.value(index)?;
        let width = self.integer_constant(self.pointer, i128::from(width));
        let is_short = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, count, width);
        let last_start = self.builder.ins().isub(count, width);
        let is_beyond = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThan, index, last_start);
        let is_outside = self.builder.ins().bor(is_short, is_beyond);
        self.trap_if(is_outside, RuntimeTrap::IndexOutOfBounds);
        Ok(self.builder.ins().iadd(data, index))
    }

    fn bytes_type(width: u8) -> types::Type {
        match width {
            2 => types::I16,
            4 => types::I32,
            _ => types::I64,
        }
    }

    fn array_parts_of(&mut self, array: ValueId) -> TranslationResult<(Value, Value)> {
        if let Some(parts) = self.array_parts.get(&array).copied() {
            return Ok(parts);
        }
        let handle = self.value(array)?;
        let data = self
            .builder
            .ins()
            .load(self.pointer, memory_flags(), handle, 0);
        let count = self
            .builder
            .ins()
            .load(types::I64, memory_flags(), handle, 8);
        Ok((data, count))
    }

    /// Выделение в регионе — сдвиг указателя прямо в коде функции (правило G: это быстро
    /// и разрешено в `realtime`). Заголовок региона: адрес памяти, занято, ёмкость (по 8 байт).
    /// Правила те же, что у интерпретатора: смещение выравнивается под элемент, массив
    /// помещается целиком или не выделяется (`Error(RegionFull)`).
    fn allocate_array_in_region(
        &mut self,
        region: Value,
        count: Value,
        fill: ArrayFill,
        element_type: &IrType,
        result: EnumId,
    ) -> TranslationResult<Value> {
        let (element_size, element_alignment) = self.size_and_alignment(element_type);
        let element_alignment = element_alignment.max(1);
        let pointer = self.pointer;
        let base = self.builder.ins().load(pointer, memory_flags(), region, 0);
        let used = self
            .builder
            .ins()
            .load(types::I64, memory_flags(), region, 8);
        let capacity = self
            .builder
            .ins()
            .load(types::I64, memory_flags(), region, 16);

        // Смещение, выровненное под элемент (выравнивание — степень двойки).
        let alignment_minus_one =
            self.integer_constant(types::I64, i128::from(element_alignment - 1));
        let mask = self.integer_constant(types::I64, !i128::from(element_alignment - 1));
        let rounded = self.builder.ins().iadd(used, alignment_minus_one);
        let offset = self.builder.ins().band(rounded, mask);
        // Конец массива; переполнение при подсчёте тоже значит «не помещается».
        let size = self.integer_constant(types::I64, i128::from(element_size));
        let (bytes, bytes_overflow) = self.builder.ins().umul_overflow(count, size);
        let (end, end_overflow) = self.builder.ins().uadd_overflow(offset, bytes);
        let too_big = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThan, end, capacity);
        let overflow = self.builder.ins().bor(bytes_overflow, end_overflow);
        let is_full = self.builder.ins().bor(overflow, too_big);

        let full_block = self.builder.create_block();
        let fits_block = self.builder.create_block();
        let fill_header = self.builder.create_block();
        let fill_body = self.builder.create_block();
        let done_block = self.builder.create_block();
        let join_block = self.builder.create_block();
        let result_value = self.builder.append_block_param(join_block, pointer);
        let fill_index = self.builder.append_block_param(fill_header, types::I64);
        self.builder.set_cold_block(full_block);
        self.builder
            .ins()
            .brif(is_full, full_block, &[], fits_block, &[]);

        // Не помещается: `Error(MemoryError.RegionFull)`.
        self.builder.switch_to_block(full_block);
        let error_index = self.variant_index(result, "Error")?;
        let IrType::Enum(memory_error) =
            self.module.enums[result.0].variants[error_index].payload[0]
        else {
            return Err("`MemoryError` is missing".to_string());
        };
        let region_full_index = self.variant_index(memory_error, "RegionFull")?;
        let region_full = self.make_variant(memory_error, region_full_index, &[]);
        let error_value = self.make_variant(result, error_index, &[region_full]);
        self.builder
            .ins()
            .jump(join_block, &[BlockArg::Value(error_value)]);

        // Помещается: занять место и заполнить элементы копиями `initial` (или элементами
        // исходного массива).
        self.builder.switch_to_block(fits_block);
        self.builder.ins().store(memory_flags(), end, region, 8);
        let data = self.builder.ins().iadd(base, offset);
        let zero = self.integer_constant(types::I64, 0);
        self.builder
            .ins()
            .jump(fill_header, &[BlockArg::Value(zero)]);

        self.builder.switch_to_block(fill_header);
        let has_more = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, fill_index, count);
        self.builder
            .ins()
            .brif(has_more, fill_body, &[], done_block, &[]);

        self.builder.switch_to_block(fill_body);
        let element_offset = self.builder.ins().imul(fill_index, size);
        let element_address = self.builder.ins().iadd(data, element_offset);
        match fill {
            ArrayFill::Repeat(initial) => {
                self.store_value(element_address, 0, initial, element_type);
            }
            ArrayFill::CopyFrom(source) => {
                let source_address = self.builder.ins().iadd(source, element_offset);
                self.copy_memory(element_address, source_address, element_type);
            }
        }
        let one = self.integer_constant(types::I64, 1);
        let next_index = self.builder.ins().iadd(fill_index, one);
        self.builder
            .ins()
            .jump(fill_header, &[BlockArg::Value(next_index)]);

        // Ручка массива (адрес и число элементов) в варианте `Ok`.
        self.builder.switch_to_block(done_block);
        let array_type = IrType::Array(Box::new(element_type.clone()));
        let handle = self.new_slot(&array_type);
        self.builder.ins().store(memory_flags(), data, handle, 0);
        self.builder.ins().store(memory_flags(), count, handle, 8);
        let ok_index = self.variant_index(result, "Ok")?;
        let ok_value = self.make_variant(result, ok_index, &[handle]);
        self.builder
            .ins()
            .jump(join_block, &[BlockArg::Value(ok_value)]);

        self.builder.switch_to_block(join_block);
        Ok(result_value)
    }

    /// `frame.GrowArray(array, count, filler)`: продлить массив на месте, если он — последнее
    /// выделение региона (конец массива == адрес памяти + занято) и места хватает; новые
    /// элементы — копии `filler`. Иначе `Error(RegionFull)`. Те же правила, что у интерпретатора
    /// и своего генератора.
    #[allow(clippy::too_many_arguments)]
    fn grow_array_in_region(
        &mut self,
        region: Value,
        data: Value,
        old_count: Value,
        count: Value,
        initial: Value,
        element_type: &IrType,
        result: EnumId,
    ) -> TranslationResult<Value> {
        let (element_size, _) = self.size_and_alignment(element_type);
        let pointer = self.pointer;
        let base = self.builder.ins().load(pointer, memory_flags(), region, 0);
        let used = self
            .builder
            .ins()
            .load(types::I64, memory_flags(), region, 8);
        let capacity = self
            .builder
            .ins()
            .load(types::I64, memory_flags(), region, 16);
        let size = self.integer_constant(types::I64, i128::from(element_size));
        // Конец старого массива должен совпасть с отметкой «занято» (последнее выделение).
        let (old_bytes, old_overflow) = self.builder.ins().umul_overflow(old_count, size);
        let (old_end, old_end_overflow) = self.builder.ins().uadd_overflow(data, old_bytes);
        let region_end = self.builder.ins().iadd(base, used);
        let is_last = self.builder.ins().icmp(IntCC::Equal, old_end, region_end);
        // Конец нового массива и его место в регионе.
        let (new_bytes, new_overflow) = self.builder.ins().umul_overflow(count, size);
        let (new_end, new_end_overflow) = self.builder.ins().uadd_overflow(data, new_bytes);
        let new_used = self.builder.ins().isub(new_end, base);
        let too_big = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThan, new_used, capacity);
        let growing = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThan, count, old_count);
        let not_growing = self.builder.ins().icmp_imm_u(IntCC::Equal, growing, 0);
        let not_last = self.builder.ins().icmp_imm_u(IntCC::Equal, is_last, 0);
        let overflow = self.builder.ins().bor(old_overflow, old_end_overflow);
        let overflow = self.builder.ins().bor(overflow, new_overflow);
        let overflow = self.builder.ins().bor(overflow, new_end_overflow);
        let is_full = self.builder.ins().bor(overflow, too_big);
        let is_full = self.builder.ins().bor(is_full, not_last);
        let is_full = self.builder.ins().bor(is_full, not_growing);

        let full_block = self.builder.create_block();
        let fits_block = self.builder.create_block();
        let fill_header = self.builder.create_block();
        let fill_body = self.builder.create_block();
        let done_block = self.builder.create_block();
        let join_block = self.builder.create_block();
        let result_value = self.builder.append_block_param(join_block, pointer);
        let fill_index = self.builder.append_block_param(fill_header, types::I64);
        self.builder.set_cold_block(full_block);
        self.builder
            .ins()
            .brif(is_full, full_block, &[], fits_block, &[]);

        // Не продлить: `Error(MemoryError.RegionFull)`.
        self.builder.switch_to_block(full_block);
        let error_index = self.variant_index(result, "Error")?;
        let IrType::Enum(memory_error) =
            self.module.enums[result.0].variants[error_index].payload[0]
        else {
            return Err("`MemoryError` is missing".to_string());
        };
        let region_full_index = self.variant_index(memory_error, "RegionFull")?;
        let region_full = self.make_variant(memory_error, region_full_index, &[]);
        let error_value = self.make_variant(result, error_index, &[region_full]);
        self.builder
            .ins()
            .jump(join_block, &[BlockArg::Value(error_value)]);

        // Продлить: занять место и заполнить новые элементы копиями `filler`.
        self.builder.switch_to_block(fits_block);
        self.builder
            .ins()
            .store(memory_flags(), new_used, region, 8);
        self.builder
            .ins()
            .jump(fill_header, &[BlockArg::Value(old_count)]);

        self.builder.switch_to_block(fill_header);
        let has_more = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, fill_index, count);
        self.builder
            .ins()
            .brif(has_more, fill_body, &[], done_block, &[]);

        self.builder.switch_to_block(fill_body);
        let element_offset = self.builder.ins().imul(fill_index, size);
        let element_address = self.builder.ins().iadd(data, element_offset);
        self.store_value(element_address, 0, initial, element_type);
        let one = self.integer_constant(types::I64, 1);
        let next_index = self.builder.ins().iadd(fill_index, one);
        self.builder
            .ins()
            .jump(fill_header, &[BlockArg::Value(next_index)]);

        // `Ok(ручка)`: те же данные, новое число элементов.
        self.builder.switch_to_block(done_block);
        let array_type = IrType::Array(Box::new(element_type.clone()));
        let handle = self.new_slot(&array_type);
        self.builder.ins().store(memory_flags(), data, handle, 0);
        self.builder.ins().store(memory_flags(), count, handle, 8);
        let ok_index = self.variant_index(result, "Ok")?;
        let ok_value = self.make_variant(result, ok_index, &[handle]);
        self.builder
            .ins()
            .jump(join_block, &[BlockArg::Value(ok_value)]);

        self.builder.switch_to_block(join_block);
        Ok(result_value)
    }

    fn translate_constant(
        &mut self,
        constant: &Constant,
        result_type: &IrType,
    ) -> TranslationResult<Option<Value>> {
        Ok(Some(match (constant, result_type) {
            (Constant::Unit, _) => return Ok(None),
            (Constant::Boolean(value), _) => {
                self.builder.ins().iconst(types::I8, i64::from(*value))
            }
            (Constant::Integer(value), _) => {
                let machine = self.machine_type_of(result_type)?;
                self.integer_constant(machine, *value)
            }
            (Constant::Float(value), IrType::Float32) => self.builder.ins().f32const(*value as f32),
            (Constant::Float(value), _) => self.builder.ins().f64const(*value),
            (Constant::Text(text), _) => {
                let bytes = *self
                    .external
                    .texts
                    .get(text)
                    .ok_or("a text constant was not declared")?;
                let address = self.builder.ins().symbol_value(self.pointer, bytes);
                let count = self.integer_constant(types::I64, text.len() as i128);
                let handle = self.new_slot(&IrType::Text);
                self.builder.ins().store(memory_flags(), address, handle, 0);
                self.builder.ins().store(memory_flags(), count, handle, 8);
                handle
            }
        }))
    }

    fn make_variant(&mut self, layout: EnumId, variant: usize, payload: &[Value]) -> Value {
        let enum_type = IrType::Enum(layout);
        let address = self.new_slot(&enum_type);
        let placement = self.layout.enums[layout.0].clone();
        let tag_type = tag_machine_type(placement.tag_size);
        let tag = self.integer_constant(tag_type, variant as i128);
        self.builder.ins().store(memory_flags(), tag, address, 0);
        let field_types = self.module.enums[layout.0].variants[variant]
            .payload
            .clone();
        for ((value, offset), field_type) in payload
            .iter()
            .zip(&placement.variant_field_offsets[variant])
            .zip(&field_types)
        {
            self.store_value(address, *offset, *value, field_type);
        }
        address
    }

    /// Номер варианта как `u32` (тип `tag` в IR), из байта, двух или четырёх байт памяти.
    fn load_tag(&mut self, layout: EnumId, address: Value) -> Value {
        let tag_type = tag_machine_type(self.layout.enums[layout.0].tag_size);
        let tag = self
            .builder
            .ins()
            .load(tag_type, memory_flags(), address, 0);
        if tag_type == types::I32 {
            tag
        } else {
            self.builder.ins().uextend(types::I32, tag)
        }
    }

    fn variant_index(&self, layout: EnumId, name: &str) -> TranslationResult<usize> {
        self.module.enums[layout.0]
            .variants
            .iter()
            .position(|variant| variant.name == name)
            .ok_or_else(|| {
                format!(
                    "`{}` has no variant `{name}`",
                    self.module.enums[layout.0].name
                )
            })
    }

    /// `Option`: `Some(value)`, если `is_present`, иначе `None` — без ветвлений.
    fn make_option(
        &mut self,
        layout: EnumId,
        is_present: Value,
        value: Value,
    ) -> TranslationResult<Value> {
        let some = self.variant_index(layout, "Some")?;
        let none = self.variant_index(layout, "None")?;
        let some_value = self.make_variant(layout, some, &[value]);
        let none_value = self.make_variant(layout, none, &[]);
        Ok(self
            .builder
            .ins()
            .select(is_present, some_value, none_value))
    }

    /// `Result<Text, MemoryError>`: `Ok(текст)`, если `succeeded`, иначе `Error(RegionFull)`.
    fn text_result(
        &mut self,
        result: EnumId,
        succeeded: Value,
        text: Value,
    ) -> TranslationResult<Value> {
        let ok_index = self.variant_index(result, "Ok")?;
        let error_index = self.variant_index(result, "Error")?;
        let IrType::Enum(memory_error) =
            self.module.enums[result.0].variants[error_index].payload[0]
        else {
            return Err("`MemoryError` is missing".to_string());
        };
        let region_full_index = self.variant_index(memory_error, "RegionFull")?;
        let region_full = self.make_variant(memory_error, region_full_index, &[]);
        let ok_value = self.make_variant(result, ok_index, &[text]);
        let error_value = self.make_variant(result, error_index, &[region_full]);
        Ok(self.builder.ins().select(succeeded, ok_value, error_value))
    }

    /// `name.Part(start, end)`: проверка границ, затем проверка, что ни одна граница не
    /// попала на байт продолжения символа (`10xxxxxx`), и новая ручка на те же байты.
    fn translate_text_part(
        &mut self,
        text: ValueId,
        start: ValueId,
        end: ValueId,
    ) -> TranslationResult<Value> {
        let handle = self.value(text)?;
        let bytes = self
            .builder
            .ins()
            .load(self.pointer, memory_flags(), handle, 0);
        let count = self
            .builder
            .ins()
            .load(types::I64, memory_flags(), handle, 8);
        let start = self.value(start)?;
        let end = self.value(end)?;
        let reversed = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThan, start, end);
        let too_long = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThan, end, count);
        let is_outside = self.builder.ins().bor(reversed, too_long);
        self.trap_if(is_outside, RuntimeTrap::SliceOutOfBounds);
        for position in [start, end] {
            // Граница в конце текста допустима всегда; иначе байт на границе — не
            // продолжение символа.
            let inside = self
                .builder
                .ins()
                .icmp(IntCC::UnsignedLessThan, position, count);
            let check = self.builder.create_block();
            let done = self.builder.create_block();
            self.builder.ins().brif(inside, check, &[], done, &[]);
            self.builder.switch_to_block(check);
            let byte = self.load_text_part(bytes, position, types::I8);
            let marked = self.builder.ins().band_imm_u(byte, 0xC0);
            let splits = self.builder.ins().icmp_imm_u(IntCC::Equal, marked, 0x80);
            self.trap_if(splits, RuntimeTrap::TextSplitsCharacter);
            self.builder.ins().jump(done, &[]);
            self.builder.switch_to_block(done);
        }
        let part_bytes = self.builder.ins().iadd(bytes, start);
        let part_count = self.builder.ins().isub(end, start);
        let part = self.new_slot(&IrType::Text);
        self.builder
            .ins()
            .store(memory_flags(), part_bytes, part, 0);
        self.builder
            .ins()
            .store(memory_flags(), part_count, part, 8);
        Ok(part)
    }

    fn system_functions(&self) -> TranslationResult<[FuncRef; 6]> {
        self.external
            .system_functions
            .ok_or_else(|| "the file and clock functions are not declared".to_string())
    }

    /// Вывод звука: вызов функции среды выполнения (`AUDIO_OPEN_NAME`…).
    fn translate_audio(
        &mut self,
        request: AudioRequest,
        arguments: &[ValueId],
        result: Option<EnumId>,
    ) -> TranslationResult<Option<Value>> {
        let [open, frames_wanted, write, is_open, close] = self
            .external
            .audio_functions
            .ok_or("the audio functions are not declared")?;
        match (request, arguments) {
            (AudioRequest::Open, [rate]) => {
                let rate = self.value(*rate)?;
                let call = self.builder.ins().call(open, &[rate]);
                let status = self.builder.inst_results(call)[0];
                let result = result.ok_or("`audio open` gives a `Result`")?;
                Ok(Some(self.service_result(result, "AudioError", status)?))
            }
            (AudioRequest::FramesWanted, []) => {
                let call = self.builder.ins().call(frames_wanted, &[]);
                Ok(Some(self.builder.inst_results(call)[0]))
            }
            (AudioRequest::Write, [samples]) => {
                let (address, count) = self.array_parts_of(*samples)?;
                let call = self.builder.ins().call(write, &[address, count]);
                Ok(Some(self.builder.inst_results(call)[0]))
            }
            (AudioRequest::IsOpen, []) => {
                let call = self.builder.ins().call(is_open, &[]);
                Ok(Some(self.builder.inst_results(call)[0]))
            }
            (AudioRequest::Close, []) => {
                self.builder.ins().call(close, &[]);
                Ok(None)
            }
            _ => Err(format!("`audio {}` with wrong values", request.name())),
        }
    }

    /// Сеть: вызов функции среды выполнения (`NETWORK_UDP_OPEN_NAME`…).
    fn translate_network(
        &mut self,
        request: NetworkRequest,
        arguments: &[ValueId],
    ) -> TranslationResult<Option<Value>> {
        let [
            open,
            port_of,
            send,
            receive,
            sender,
            close,
            resolve,
            resolved,
            tcp,
        ] = self
            .external
            .network_functions
            .ok_or("the network functions are not declared")?;
        if let Some(number) = request.tcp_number() {
            return self.translate_tcp(request, number, tcp, arguments);
        }
        let call = match (request, arguments) {
            (NetworkRequest::UdpOpen, [port]) => {
                let port = self.value(*port)?;
                self.builder.ins().call(open, &[port])
            }
            (NetworkRequest::UdpPort, [socket]) => {
                let socket = self.value(*socket)?;
                self.builder.ins().call(port_of, &[socket])
            }
            (NetworkRequest::UdpSend, [socket, high, low, port, bytes]) => {
                let socket = self.value(*socket)?;
                let high = self.value(*high)?;
                let low = self.value(*low)?;
                let port = self.value(*port)?;
                let (address, count) = self.array_parts_of(*bytes)?;
                self.builder
                    .ins()
                    .call(send, &[socket, high, low, port, address, count])
            }
            (NetworkRequest::UdpReceive, [socket, buffer]) => {
                let socket = self.value(*socket)?;
                let (buffer, buffer_count) = self.array_parts_of(*buffer)?;
                self.builder
                    .ins()
                    .call(receive, &[socket, buffer, buffer_count])
            }
            (NetworkRequest::UdpSender, [part]) => {
                let part = self.value(*part)?;
                self.builder.ins().call(sender, &[part])
            }
            (NetworkRequest::UdpClose, [socket]) => {
                let socket = self.value(*socket)?;
                self.builder.ins().call(close, &[socket]);
                return Ok(None);
            }
            (NetworkRequest::Resolve, [name]) => {
                let (name, name_count) = self.array_parts_of(*name)?;
                self.builder.ins().call(resolve, &[name, name_count])
            }
            (NetworkRequest::ResolvedAddress, [number, part]) => {
                let number = self.value(*number)?;
                let part = self.value(*part)?;
                self.builder.ins().call(resolved, &[number, part])
            }
            _ => return Err(format!("`network {}` with wrong values", request.name())),
        };
        Ok(Some(self.builder.inst_results(call)[0]))
    }

    /// TCP: одна функция среды выполнения (`NETWORK_TCP_NAME`) — числа по порядку (сокет
    /// первым, кроме `TcpListen` и `TcpConnect`), массив байтов — адресом и длиной.
    fn translate_tcp(
        &mut self,
        request: NetworkRequest,
        number: u32,
        tcp: FuncRef,
        arguments: &[ValueId],
    ) -> TranslationResult<Option<Value>> {
        let word = types::I64;
        let pointer = self.pointer;
        let zero = self.builder.ins().iconst(word, 0);
        let mut numbers = Vec::new();
        let mut bytes = (self.builder.ins().iconst(pointer, 0), zero);
        for argument in arguments {
            if matches!(self.ir_type(*argument), IrType::Array(_)) {
                bytes = self.array_parts_of(*argument)?;
            } else {
                let value = self.value(*argument)?;
                let value = match self.builder.func.dfg.value_type(value) {
                    types::I64 => value,
                    _ => self.builder.ins().uextend(word, value),
                };
                numbers.push(value);
            }
        }
        let (handle, rest) = match request {
            NetworkRequest::TcpListen | NetworkRequest::TcpConnect => (zero, &numbers[..]),
            _ => match numbers.split_first() {
                Some((handle, rest)) => (*handle, rest),
                None => return Err(format!("`network {}` without a socket", request.name())),
            },
        };
        let value = |position: usize| rest.get(position).copied().unwrap_or(zero);
        let request_number = self.builder.ins().iconst(types::I32, i64::from(number));
        let call = self.builder.ins().call(
            tcp,
            &[
                request_number,
                handle,
                value(0),
                value(1),
                value(2),
                bytes.0,
                bytes.1,
            ],
        );
        if request == NetworkRequest::TcpClose {
            return Ok(None);
        }
        Ok(Some(self.builder.inst_results(call)[0]))
    }

    /// Экран и ввод: вызов функции среды выполнения (`SCREEN_OPEN_NAME`…).
    fn translate_screen(
        &mut self,
        request: ScreenRequest,
        arguments: &[ValueId],
        result: Option<EnumId>,
    ) -> TranslationResult<Option<Value>> {
        let [
            open,
            show,
            query,
            mouse,
            close,
            gamepad_query,
            gamepad_axis,
            gamepad_vibrate,
            typed_text,
        ] = self
            .external
            .screen_functions
            .ok_or("the screen functions are not declared")?;
        let status = match request {
            ScreenRequest::Open => {
                let [width, height, title] = arguments else {
                    return Err("`screen open` takes three values".to_string());
                };
                let width = self.value(*width)?;
                let height = self.value(*height)?;
                let (title_address, title_count) = self.array_parts_of(*title)?;
                let call = self
                    .builder
                    .ins()
                    .call(open, &[width, height, title_address, title_count]);
                self.builder.inst_results(call)[0]
            }
            ScreenRequest::Show => {
                let [texels, width, height, srgb] = arguments else {
                    return Err("`screen show` takes four values".to_string());
                };
                let (address, count) = self.array_parts_of(*texels)?;
                let width = self.value(*width)?;
                let height = self.value(*height)?;
                let srgb = self.value(*srgb)?;
                let call = self
                    .builder
                    .ins()
                    .call(show, &[address, count, width, height, srgb]);
                self.builder.inst_results(call)[0]
            }
            ScreenRequest::IsOpen
            | ScreenRequest::IsInBackground
            | ScreenRequest::IsKeyDown
            | ScreenRequest::WasKeyPressed => {
                let question = match request {
                    ScreenRequest::IsOpen => 0,
                    ScreenRequest::IsKeyDown => 1,
                    ScreenRequest::WasKeyPressed => 2,
                    _ => 3,
                };
                let question = self.builder.ins().iconst(types::I32, question);
                let key = match arguments {
                    [key] => self.value(*key)?,
                    _ => self.builder.ins().iconst(types::I32, 0),
                };
                let call = self.builder.ins().call(query, &[question, key]);
                return Ok(Some(self.builder.inst_results(call)[0]));
            }
            ScreenRequest::MouseX
            | ScreenRequest::MouseY
            | ScreenRequest::MouseWheel
            | ScreenRequest::MouseMovementX
            | ScreenRequest::MouseMovementY => {
                let question = match request {
                    ScreenRequest::MouseX => 0,
                    ScreenRequest::MouseY => 1,
                    ScreenRequest::MouseWheel => 2,
                    ScreenRequest::MouseMovementX => 3,
                    _ => 4,
                };
                let question = self.builder.ins().iconst(types::I8, question);
                let call = self.builder.ins().call(mouse, &[question]);
                return Ok(Some(self.builder.inst_results(call)[0]));
            }
            ScreenRequest::GamepadConnected
            | ScreenRequest::GamepadButtonDown
            | ScreenRequest::GamepadButtonPressed => {
                let question = match request {
                    ScreenRequest::GamepadConnected => 0,
                    ScreenRequest::GamepadButtonDown => 1,
                    _ => 2,
                };
                let question = self.builder.ins().iconst(types::I32, question);
                let (player, button) = match arguments {
                    [player] => (
                        self.value(*player)?,
                        self.builder.ins().iconst(types::I32, 0),
                    ),
                    [player, button] => (self.value(*player)?, self.value(*button)?),
                    _ => return Err("`screen gamepad` with wrong values".to_string()),
                };
                let call = self
                    .builder
                    .ins()
                    .call(gamepad_query, &[question, player, button]);
                return Ok(Some(self.builder.inst_results(call)[0]));
            }
            ScreenRequest::GamepadAxis => {
                let [player, axis] = arguments else {
                    return Err("`screen gamepad_axis` takes two values".to_string());
                };
                let player = self.value(*player)?;
                let axis = self.value(*axis)?;
                let call = self.builder.ins().call(gamepad_axis, &[player, axis]);
                return Ok(Some(self.builder.inst_results(call)[0]));
            }
            ScreenRequest::GamepadVibrate => {
                let [player, low, high] = arguments else {
                    return Err("`screen gamepad_vibrate` takes three values".to_string());
                };
                let values = [self.value(*player)?, self.value(*low)?, self.value(*high)?];
                self.builder.ins().call(gamepad_vibrate, &values);
                return Ok(None);
            }
            ScreenRequest::TypedText => {
                let text = self.new_slot(&IrType::Text);
                self.builder.ins().call(typed_text, &[text]);
                return Ok(Some(text));
            }
            ScreenRequest::CaptureMouse => {
                let [captured] = arguments else {
                    return Err("`screen capture_mouse` takes one value".to_string());
                };
                let captured = self.value(*captured)?;
                let captured = self.builder.ins().uextend(types::I32, captured);
                let question = self.builder.ins().iconst(types::I32, 4);
                self.builder.ins().call(query, &[question, captured]);
                return Ok(None);
            }
            ScreenRequest::Close => {
                self.builder.ins().call(close, &[]);
                return Ok(None);
            }
        };
        let result = result.ok_or("`screen` open and show give a `Result`")?;
        Ok(Some(self.service_result(result, "ScreenError", status)?))
    }

    /// `Result<unit, ScreenError>` по состоянию: 1 — `Ok`, 0 — `Unavailable`, 2 — `AlreadyOpen`,
    /// 3 — `NotOpen`, иначе — `Failed`.
    fn service_result(
        &mut self,
        result: EnumId,
        error_name: &str,
        status: Value,
    ) -> TranslationResult<Value> {
        let ok_index = self.variant_index(result, "Ok")?;
        let error_index = self.variant_index(result, "Error")?;
        let IrType::Enum(screen_error) =
            self.module.enums[result.0].variants[error_index].payload[0]
        else {
            return Err(format!("`{error_name}` is missing"));
        };
        let failed_index = self.variant_index(screen_error, "Failed")?;
        let failed = self.make_variant(screen_error, failed_index, &[]);
        let mut chosen = self.make_variant(result, error_index, &[failed]);
        for (code, name) in [(0, "Unavailable"), (2, "AlreadyOpen"), (3, "NotOpen")] {
            let index = self.variant_index(screen_error, name)?;
            let reason = self.make_variant(screen_error, index, &[]);
            let error = self.make_variant(result, error_index, &[reason]);
            let matches = self.builder.ins().icmp_imm_u(IntCC::Equal, status, code);
            chosen = self.builder.ins().select(matches, error, chosen);
        }
        let ok_value = self.make_variant(result, ok_index, &[]);
        let is_ok = self.builder.ins().icmp_imm_u(IntCC::Equal, status, 1);
        Ok(self.builder.ins().select(is_ok, ok_value, chosen))
    }

    /// `Result<…, FileError>` по состоянию функции файлов (см. `FILE_READ_NAME`):
    /// 1 — `Ok(contents)` (или `Ok` без данных), иначе вариант `FileError`.
    fn file_result(
        &mut self,
        result: EnumId,
        status: Value,
        contents: Option<Value>,
    ) -> TranslationResult<Value> {
        let ok_index = self.variant_index(result, "Ok")?;
        let error_index = self.variant_index(result, "Error")?;
        let IrType::Enum(file_error) = self.module.enums[result.0].variants[error_index].payload[0]
        else {
            return Err("`FileError` is missing".to_string());
        };
        let failed_index = self.variant_index(file_error, "Failed")?;
        let failed = self.make_variant(file_error, failed_index, &[]);
        let mut chosen = self.make_variant(result, error_index, &[failed]);
        for (code, name) in [
            (0, "RegionFull"),
            (2, "InvalidUtf8"),
            (3, "NotFound"),
            (4, "AccessDenied"),
        ] {
            let index = self.variant_index(file_error, name)?;
            let reason = self.make_variant(file_error, index, &[]);
            let error = self.make_variant(result, error_index, &[reason]);
            let matches = self.builder.ins().icmp_imm_u(IntCC::Equal, status, code);
            chosen = self.builder.ins().select(matches, error, chosen);
        }
        let payload: Vec<Value> = contents.into_iter().collect();
        let ok_value = self.make_variant(result, ok_index, &payload);
        let is_ok = self.builder.ins().icmp_imm_u(IntCC::Equal, status, 1);
        Ok(self.builder.ins().select(is_ok, ok_value, chosen))
    }

    /// Результат `TextFromBytes`: 1 — `Ok(text)`, 0 — `Error(RegionFull)`, 2 — `Error(InvalidUtf8)`.
    fn text_from_bytes_result(
        &mut self,
        result: EnumId,
        status: Value,
        text: Value,
    ) -> TranslationResult<Value> {
        let ok_index = self.variant_index(result, "Ok")?;
        let error_index = self.variant_index(result, "Error")?;
        let IrType::Enum(text_error) = self.module.enums[result.0].variants[error_index].payload[0]
        else {
            return Err("`TextError` is missing".to_string());
        };
        let region_full_index = self.variant_index(text_error, "RegionFull")?;
        let invalid_index = self.variant_index(text_error, "InvalidUtf8")?;
        let region_full = self.make_variant(text_error, region_full_index, &[]);
        let region_full = self.make_variant(result, error_index, &[region_full]);
        let invalid = self.make_variant(text_error, invalid_index, &[]);
        let invalid = self.make_variant(result, error_index, &[invalid]);
        let ok_value = self.make_variant(result, ok_index, &[text]);
        let is_invalid = self.builder.ins().icmp_imm_u(IntCC::Equal, status, 2);
        let is_ok = self.builder.ins().icmp_imm_u(IntCC::Equal, status, 1);
        let error_value = self.builder.ins().select(is_invalid, invalid, region_full);
        Ok(self.builder.ins().select(is_ok, ok_value, error_value))
    }

    /// `frame.TextOf(value)` и `frame.TextOf($"…{value}…")`: каждое значение и его вид —
    /// функции среды выполнения; она копит части и кладёт текст в регион на последней.
    fn translate_text_format(
        &mut self,
        region: ValueId,
        values: &[ValueId],
        fraction_digits: &[Option<u8>],
        result: EnumId,
    ) -> TranslationResult<Value> {
        let [_, format, _] = self
            .external
            .text_functions
            .ok_or("the text functions are not declared")?;
        let region = self.value(region)?;
        let new_text = self.new_slot(&IrType::Text);
        let mut succeeded = None;
        for (position, value) in values.iter().enumerate() {
            let is_last = position + 1 == values.len();
            let digits = fraction_digits.get(position).copied().flatten();
            let (kind, extra, integer, floats) = self.text_format_piece(*value, digits)?;
            let is_last = self.builder.ins().iconst(types::I8, i64::from(is_last));
            let arguments = [
                region, kind, extra, integer, floats[0], floats[1], floats[2], floats[3], new_text,
                is_last,
            ];
            let call = self.builder.ins().call(format, &arguments);
            succeeded = Some(self.builder.inst_results(call)[0]);
        }
        let succeeded = succeeded.ok_or("a text without values")?;
        self.text_result(result, succeeded, new_text)
    }

    /// Текст со значениями во временной памяти: те же части, что у `TextFormat`, но без
    /// региона (пустой указатель) — среда кладёт текст во временную память. Ответ — ручка
    /// текста.
    fn translate_text_temporary(
        &mut self,
        values: &[ValueId],
        fraction_digits: &[Option<u8>],
    ) -> TranslationResult<Value> {
        let [_, format, _] = self
            .external
            .text_functions
            .ok_or("the text functions are not declared")?;
        let no_region = self.builder.ins().iconst(self.pointer, 0);
        let new_text = self.new_slot(&IrType::Text);
        for (position, value) in values.iter().enumerate() {
            let is_last = position + 1 == values.len();
            let digits = fraction_digits.get(position).copied().flatten();
            let (kind, extra, integer, floats) = self.text_format_piece(*value, digits)?;
            let is_last = self.builder.ins().iconst(types::I8, i64::from(is_last));
            let arguments = [
                no_region, kind, extra, integer, floats[0], floats[1], floats[2], floats[3],
                new_text, is_last,
            ];
            self.builder.ins().call(format, &arguments);
        }
        Ok(new_text)
    }

    /// Вид значения для `flick_runtime_text_format`: номер вида, добавка, целое и дробные.
    /// Цифры после точки — в добавке: у дробного — цифры + 1, у вектора — с восьмого бита.
    fn text_format_piece(
        &mut self,
        value: ValueId,
        fraction_digits: Option<u8>,
    ) -> TranslationResult<(Value, Value, Value, [Value; 4])> {
        let digits_code = fraction_digits.map_or(0, |digits| i128::from(digits) + 1);
        let value_type = self.ir_type(value).clone();
        let machine_value = self.value(value)?;
        let zero_integer = self.integer_constant(types::I64, 0);
        let zero_float = self.builder.ins().f64const(0.0);
        let mut floats = [zero_float; 4];
        let (kind, extra, integer) = match &value_type {
            IrType::Integer(integer_type) => {
                let wide = if integer_type.bits == 64 {
                    machine_value
                } else if integer_type.is_signed {
                    self.builder.ins().sextend(types::I64, machine_value)
                } else {
                    self.builder.ins().uextend(types::I64, machine_value)
                };
                (if integer_type.is_signed { 0 } else { 1 }, None, wide)
            }
            IrType::Float32 => {
                floats[0] = self.builder.ins().fpromote(types::F64, machine_value);
                let digits = self.integer_constant(types::I64, digits_code);
                (2, Some(digits), zero_integer)
            }
            IrType::Float64 => {
                floats[0] = machine_value;
                let digits = self.integer_constant(types::I64, digits_code);
                (3, Some(digits), zero_integer)
            }
            IrType::Boolean => (
                4,
                None,
                self.builder.ins().uextend(types::I64, machine_value),
            ),
            IrType::Text => {
                let address = self
                    .builder
                    .ins()
                    .load(types::I64, memory_flags(), machine_value, 0);
                let count = self
                    .builder
                    .ins()
                    .load(types::I64, memory_flags(), machine_value, 8);
                (5, Some(count), address)
            }
            IrType::Vector(lanes) => {
                for (lane, slot) in floats.iter_mut().enumerate() {
                    let number = self.builder.ins().extractlane(machine_value, lane as u8);
                    *slot = self.builder.ins().fpromote(types::F64, number);
                }
                let lanes =
                    self.integer_constant(types::I64, i128::from(*lanes) | digits_code << 8);
                (6, Some(lanes), zero_integer)
            }
            other => return Err(format!("showing `{other:?}` as text")),
        };
        let kind = self.integer_constant(types::I64, kind);
        let extra = match extra {
            Some(extra) => extra,
            None => self.integer_constant(types::I64, 0),
        };
        Ok((kind, extra, integer, floats))
    }

    /// `int32.Parse(text)`: функция среды выполнения пишет число в место памяти функции.
    fn translate_text_parse(&mut self, text: ValueId, result: EnumId) -> TranslationResult<Value> {
        let [_, _, parse] = self
            .external
            .text_functions
            .ok_or("the text functions are not declared")?;
        let some = self.variant_index(result, "Some")?;
        let number_type = self.module.enums[result.0].variants[some].payload[0].clone();
        let (kind, bits) = match &number_type {
            IrType::Integer(integer) => (if integer.is_signed { 0 } else { 1 }, integer.bits),
            IrType::Float32 => (2, 32),
            IrType::Float64 => (3, 64),
            other => return Err(format!("parsing `{other:?}`")),
        };
        let handle = self.value(text)?;
        let address = self
            .builder
            .ins()
            .load(self.pointer, memory_flags(), handle, 0);
        let count = self
            .builder
            .ins()
            .load(types::I64, memory_flags(), handle, 8);
        let integer_slot = self.new_slot(&IrType::Integer(IntegerType::INDEX));
        let float_slot = self.new_slot(&IrType::Float64);
        let kind = self.integer_constant(types::I64, kind);
        let bits = self.integer_constant(types::I64, i128::from(bits));
        let call = self.builder.ins().call(
            parse,
            &[address, count, kind, bits, integer_slot, float_slot],
        );
        let succeeded = self.builder.inst_results(call)[0];
        let number = match &number_type {
            IrType::Integer(integer) => {
                let wide = self
                    .builder
                    .ins()
                    .load(types::I64, memory_flags(), integer_slot, 0);
                let machine = self.machine_type_of(&number_type)?;
                if integer.bits == 64 {
                    wide
                } else {
                    self.builder.ins().ireduce(machine, wide)
                }
            }
            IrType::Float32 => {
                let wide = self
                    .builder
                    .ins()
                    .load(types::F64, memory_flags(), float_slot, 0);
                self.builder.ins().fdemote(types::F32, wide)
            }
            _ => self
                .builder
                .ins()
                .load(types::F64, memory_flags(), float_slot, 0),
        };
        self.make_option(result, succeeded, number)
    }

    /// `Console.Print`: вызов функции среды выполнения для вида значения.
    /// Вывод значения; `fraction_digits` дробного — в старших битах признака (`float32` —
    /// младший бит, цифры + 1 — выше) или числа мест вектора (цифры + 1 — с восьмого бита).
    fn translate_print(
        &mut self,
        value: Option<ValueId>,
        fraction_digits: Option<u8>,
        newline: bool,
    ) -> TranslationResult<()> {
        let digits_code = fraction_digits.map_or(0, |digits| i64::from(digits) + 1);
        let [integer, float, boolean, text, vector, line] = self
            .external
            .print
            .ok_or("the print functions are not declared")?;
        if let Some(value) = value {
            let value_type = self.ir_type(value).clone();
            let machine_value = self.value(value)?;
            match &value_type {
                IrType::Integer(integer_type) => {
                    let wide = if integer_type.bits == 64 {
                        machine_value
                    } else if integer_type.is_signed {
                        self.builder.ins().sextend(types::I64, machine_value)
                    } else {
                        self.builder.ins().uextend(types::I64, machine_value)
                    };
                    let is_signed = self
                        .builder
                        .ins()
                        .iconst(types::I8, i64::from(integer_type.is_signed));
                    self.builder.ins().call(integer, &[wide, is_signed]);
                }
                IrType::Float32 | IrType::Float64 => {
                    let is_float32 = value_type == IrType::Float32;
                    let wide = if is_float32 {
                        self.builder.ins().fpromote(types::F64, machine_value)
                    } else {
                        machine_value
                    };
                    let flag = self
                        .builder
                        .ins()
                        .iconst(types::I8, i64::from(is_float32) | digits_code << 1);
                    self.builder.ins().call(float, &[wide, flag]);
                }
                IrType::Boolean => {
                    self.builder.ins().call(boolean, &[machine_value]);
                }
                IrType::Text => {
                    let address =
                        self.builder
                            .ins()
                            .load(self.pointer, memory_flags(), machine_value, 0);
                    let count =
                        self.builder
                            .ins()
                            .load(types::I64, memory_flags(), machine_value, 8);
                    self.builder.ins().call(text, &[address, count]);
                }
                // `Console.PrintUtf8(bytes)`: ручка массива устроена как ручка текста.
                IrType::Array(_) => {
                    let (address, count) = self.array_parts_of(value)?;
                    self.builder.ins().call(text, &[address, count]);
                }
                IrType::Vector(lanes) => {
                    let mut arguments = vec![self.integer_constant(
                        types::I64,
                        i128::from(*lanes) | i128::from(digits_code) << 8,
                    )];
                    for lane in 0..4u8 {
                        let number = self.builder.ins().extractlane(machine_value, lane);
                        arguments.push(self.builder.ins().fpromote(types::F64, number));
                    }
                    self.builder.ins().call(vector, &arguments);
                }
                other => return Err(format!("printing `{other:?}`")),
            }
        }
        if newline {
            self.builder.ins().call(line, &[]);
        }
        Ok(())
    }

    /// Аргументы вызова в машинном виде: маленькие структуры — полями.
    fn machine_arguments(&mut self, arguments: &[ValueId]) -> TranslationResult<Vec<Value>> {
        let mut machine_arguments = Vec::new();
        for argument in arguments {
            let argument_type = self.ir_type(*argument).clone();
            let Some(value) = self.values.get(argument).copied() else {
                continue;
            };
            match register_fields(self.module, self.layout, &argument_type) {
                Some(fields) => {
                    for (offset, field_type) in fields {
                        machine_arguments.push(self.read_value(value, offset, &field_type)?);
                    }
                }
                None => machine_arguments.push(value),
            }
        }
        Ok(machine_arguments)
    }

    /// `parallel`: аргументы каждой задачи — в свой буфер в памяти функции, список
    /// «переходник + буфер» — среде выполнения, которая раздаёт задачи по ядрам и ждёт
    /// окончания всех. Буферы живы, пока идёт вызов: функция ждёт задачи.
    fn translate_parallel(
        &mut self,
        calls: &[intermediate_representation::ParallelCall],
    ) -> TranslationResult<()> {
        let slot = crate::TASK_ARGUMENT_SLOT;
        let entries = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            (calls.len() as u32 * 16).max(16),
            4,
        ));
        for (index, call) in calls.iter().enumerate() {
            let arguments = self.machine_arguments(&call.arguments)?;
            let buffer = self.builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (arguments.len() as u32 * slot).max(slot),
                4,
            ));
            let buffer_address = self.builder.ins().stack_addr(self.pointer, buffer, 0);
            for (position, argument) in arguments.into_iter().enumerate() {
                self.builder.ins().store(
                    memory_flags(),
                    argument,
                    buffer_address,
                    (position as u32 * slot) as i32,
                );
            }
            let thunk = *self
                .external
                .task_thunks
                .get(&call.function)
                .ok_or("a task thunk is not declared")?;
            let thunk_address = self.builder.ins().func_addr(self.pointer, thunk);
            let entries_address = self.builder.ins().stack_addr(self.pointer, entries, 0);
            let entry_offset = (index * 16) as i32;
            self.builder
                .ins()
                .store(memory_flags(), thunk_address, entries_address, entry_offset);
            self.builder.ins().store(
                memory_flags(),
                buffer_address,
                entries_address,
                entry_offset + 8,
            );
        }
        let entries_address = self.builder.ins().stack_addr(self.pointer, entries, 0);
        let count = self.integer_constant(types::I64, calls.len() as i128);
        let run = self
            .external
            .run_parallel
            .ok_or("the parallel runtime is not declared")?;
        self.builder.ins().call(run, &[entries_address, count]);
        Ok(())
    }

    fn translate_call(
        &mut self,
        callee: Callee,
        arguments: &[ValueId],
        result_type: &IrType,
    ) -> TranslationResult<Option<Value>> {
        let mut machine_arguments = Vec::new();
        let result_fields = register_fields(self.module, self.layout, result_type);
        let result_slot = if is_aggregate(result_type) && result_fields.is_none() {
            let address = self.new_slot(result_type);
            machine_arguments.push(address);
            Some(address)
        } else {
            None
        };
        machine_arguments.extend(self.machine_arguments(arguments)?);
        let call = match callee {
            Callee::Direct(function) => {
                let reference = self.external.callees[&function];
                self.builder.ins().call(reference, &machine_arguments)
            }
            Callee::Indirect(value) => {
                let IrType::Function(pointer_type) = self.ir_type(value).clone() else {
                    return Err(format!("v{} is not a function", value.0));
                };
                let signature = crate::signature_of_types(
                    self.frontend,
                    self.module,
                    self.layout,
                    &pointer_type.parameters,
                    &pointer_type.return_type,
                );
                let signature = self.builder.import_signature(signature);
                let address = self.value(value)?;
                self.builder
                    .ins()
                    .call_indirect(signature, address, &machine_arguments)
            }
        };
        if result_slot.is_some() {
            return Ok(result_slot);
        }
        if let Some(fields) = result_fields {
            // Поля результата пришли в регистрах: собираем структуру в своём месте.
            let results = self.builder.inst_results(call).to_vec();
            let address = self.new_slot(result_type);
            for ((offset, field_type), field) in fields.into_iter().zip(results) {
                self.store_value(address, offset, field, &field_type);
            }
            return Ok(Some(address));
        }
        Ok(self.builder.inst_results(call).first().copied())
    }

    // ----- Арифметика -----

    fn translate_unary(
        &mut self,
        operator: UnaryOperator,
        operand: ValueId,
        result_type: &IrType,
    ) -> TranslationResult<Value> {
        let value = self.value(operand)?;
        Ok(match (operator, result_type) {
            (UnaryOperator::Negate, IrType::Integer(integer)) => {
                // `-x` переполняется только для наименьшего числа со знаком и для любого
                // ненулевого числа без знака.
                let machine = self.machine_type_of(result_type)?;
                let is_overflow = if integer.is_signed {
                    let minimum = self.integer_constant(machine, integer.minimum());
                    self.builder.ins().icmp(IntCC::Equal, value, minimum)
                } else {
                    let zero = self.integer_constant(machine, 0);
                    self.builder.ins().icmp(IntCC::NotEqual, value, zero)
                };
                self.trap_if(is_overflow, RuntimeTrap::Overflow);
                self.builder.ins().ineg(value)
            }
            (UnaryOperator::Negate, _) => self.builder.ins().fneg(value),
            (UnaryOperator::BitwiseNot, _) => self.builder.ins().bnot(value),
            (UnaryOperator::LogicalNot, _) => {
                let one = self.builder.ins().iconst(types::I8, 1);
                self.builder.ins().bxor(value, one)
            }
        })
    }

    fn translate_binary(
        &mut self,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: ValueId,
        right: ValueId,
        result_type: &IrType,
    ) -> TranslationResult<Value> {
        let operand_type = self.ir_type(left).clone();
        let left_value = self.value(left)?;
        let right_value = self.value(right)?;
        match operand_type {
            IrType::Integer(integer) => self.integer_binary(
                operator,
                mode,
                left_value,
                right_value,
                right,
                integer,
                result_type,
            ),
            IrType::Float32 | IrType::Float64 | IrType::Vector(_) => {
                self.float_binary(operator, left_value, right_value, &operand_type)
            }
            other => Err(format!("arithmetic on `{other:?}`")),
        }
    }

    /// Математическая функция: одна команда процессора для числа или для всех мест вектора.
    fn translate_math(
        &mut self,
        function: MathFunction,
        arguments: &[ValueId],
    ) -> TranslationResult<Value> {
        let first = self.value(arguments[0])?;
        let second = match arguments.get(1) {
            Some(argument) => Some(self.value(*argument)?),
            None => None,
        };
        let other = || second.ok_or_else(|| format!("`{}` needs two values", function.name()));
        // Целые: меньшее и большее — одна команда (`cmov`), со знаком или без.
        if let IrType::Integer(integer) = self.ir_type(arguments[0]) {
            let signed = integer.is_signed;
            let instructions = self.builder.ins();
            return Ok(match (function, signed) {
                (MathFunction::CountOnes, _) => instructions.popcnt(first),
                (MathFunction::LeadingZeros, _) => instructions.clz(first),
                (MathFunction::TrailingZeros, _) => instructions.ctz(first),
                (MathFunction::Minimum, true) => instructions.smin(first, other()?),
                (MathFunction::Minimum, false) => instructions.umin(first, other()?),
                (MathFunction::Maximum, true) => instructions.smax(first, other()?),
                (MathFunction::Maximum, false) => instructions.umax(first, other()?),
                _ => return Err(format!("`{}` of integers", function.name())),
            });
        }
        let instructions = self.builder.ins();
        Ok(match function {
            MathFunction::SquareRoot => instructions.sqrt(first),
            MathFunction::Absolute => instructions.fabs(first),
            MathFunction::Floor => instructions.floor(first),
            MathFunction::Ceiling => instructions.ceil(first),
            MathFunction::Round => instructions.nearest(first),
            MathFunction::Truncate => instructions.trunc(first),
            MathFunction::Minimum => instructions.fmin(first, other()?),
            MathFunction::Maximum => instructions.fmax(first, other()?),
            MathFunction::CountOnes | MathFunction::LeadingZeros | MathFunction::TrailingZeros => {
                return Err(format!(
                    "`{}` of a value that is not an integer",
                    function.name()
                ));
            }
            MathFunction::Dot => {
                let IrType::Vector(lanes) = *self.ir_type(arguments[0]) else {
                    return Err("`dot` of values that are not vectors".to_string());
                };
                // Произведения — одной командой; сумма — по порядку мест, как в
                // `arithmetic::vector_dot`: ответ не зависит от процессора.
                let products = self.builder.ins().fmul(first, other()?);
                let mut sum = self.builder.ins().extractlane(products, 0);
                for lane in 1..lanes {
                    let product = self.builder.ins().extractlane(products, lane);
                    sum = self.builder.ins().fadd(sum, product);
                }
                sum
            }
        })
    }

    fn float_binary(
        &mut self,
        operator: BinaryOperator,
        left: Value,
        right: Value,
        float_type: &IrType,
    ) -> TranslationResult<Value> {
        let instructions = self.builder.ins();
        Ok(match operator {
            BinaryOperator::Add => instructions.fadd(left, right),
            BinaryOperator::Subtract => instructions.fsub(left, right),
            BinaryOperator::Multiply => instructions.fmul(left, right),
            BinaryOperator::Divide => instructions.fdiv(left, right),
            BinaryOperator::Remainder => {
                let function = if *float_type == IrType::Float32 {
                    self.external.float32_remainder
                } else {
                    self.external.float64_remainder
                }
                .ok_or_else(|| "the remainder function was not declared".to_string())?;
                let call = self.builder.ins().call(function, &[left, right]);
                self.builder.inst_results(call)[0]
            }
            _ => return Err("a bitwise operation on floats".to_string()),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn integer_binary(
        &mut self,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: Value,
        right: Value,
        right_id: ValueId,
        integer: IntegerType,
        result_type: &IrType,
    ) -> TranslationResult<Value> {
        let machine = self.machine_type_of(&IrType::Integer(integer))?;
        match operator {
            BinaryOperator::Add | BinaryOperator::Subtract | BinaryOperator::Multiply => {
                if mode == ArithmeticMode::Wrapping {
                    let instructions = self.builder.ins();
                    return Ok(match operator {
                        BinaryOperator::Add => instructions.iadd(left, right),
                        BinaryOperator::Subtract => instructions.isub(left, right),
                        _ => instructions.imul(left, right),
                    });
                }
                let (result, is_overflow) = {
                    let instructions = self.builder.ins();
                    match (operator, integer.is_signed) {
                        (BinaryOperator::Add, true) => instructions.sadd_overflow(left, right),
                        (BinaryOperator::Add, false) => instructions.uadd_overflow(left, right),
                        (BinaryOperator::Subtract, true) => instructions.ssub_overflow(left, right),
                        (BinaryOperator::Subtract, false) => {
                            instructions.usub_overflow(left, right)
                        }
                        (_, true) => instructions.smul_overflow(left, right),
                        (_, false) => instructions.umul_overflow(left, right),
                    }
                };
                match mode {
                    ArithmeticMode::Checked => {
                        self.trap_if(is_overflow, RuntimeTrap::Overflow);
                        Ok(result)
                    }
                    ArithmeticMode::Saturating => {
                        let saturated =
                            self.saturation_bound(operator, left, right, integer, machine);
                        Ok(self.builder.ins().select(is_overflow, saturated, result))
                    }
                    ArithmeticMode::Optional(layout) => {
                        let is_present = {
                            let one = self.builder.ins().iconst(types::I8, 1);
                            self.builder.ins().bxor(is_overflow, one)
                        };
                        let _ = result_type;
                        self.make_option(layout, is_present, result)
                    }
                    ArithmeticMode::Wrapping => unreachable!("обработано выше"),
                }
            }
            BinaryOperator::Divide | BinaryOperator::Remainder => {
                let zero = self.integer_constant(machine, 0);
                let is_zero = self.builder.ins().icmp(IntCC::Equal, right, zero);
                self.trap_if(is_zero, RuntimeTrap::DivisionByZero);
                if !integer.is_signed {
                    return Ok(if operator == BinaryOperator::Divide {
                        self.builder.ins().udiv(left, right)
                    } else {
                        self.builder.ins().urem(left, right)
                    });
                }
                let minus_one = self.integer_constant(machine, -1);
                let is_minus_one = self.builder.ins().icmp(IntCC::Equal, right, minus_one);
                if operator == BinaryOperator::Divide {
                    // Наименьшее / -1 не помещается в тип.
                    let minimum = self.integer_constant(machine, integer.minimum());
                    let is_minimum = self.builder.ins().icmp(IntCC::Equal, left, minimum);
                    let is_overflow = self.builder.ins().band(is_minimum, is_minus_one);
                    self.trap_if(is_overflow, RuntimeTrap::Overflow);
                    Ok(self.builder.ins().sdiv(left, right))
                } else {
                    // x % -1 == 0 всегда; деление на 1 даёт тот же ответ без особого случая
                    // процессора (наименьшее % -1).
                    let one = self.integer_constant(machine, 1);
                    let divisor = self.builder.ins().select(is_minus_one, one, right);
                    Ok(self.builder.ins().srem(left, divisor))
                }
            }
            BinaryOperator::BitwiseAnd => Ok(self.builder.ins().band(left, right)),
            BinaryOperator::BitwiseOr => Ok(self.builder.ins().bor(left, right)),
            BinaryOperator::BitwiseXor => Ok(self.builder.ins().bxor(left, right)),
            BinaryOperator::ShiftLeft | BinaryOperator::ShiftRight => {
                // Величина сдвига — любое целое; отрицательная как число без знака огромна.
                let IrType::Integer(amount_type) = self.ir_type(right_id).clone() else {
                    return Err("a shift by a value that is not an integer".to_string());
                };
                let amount_machine = self.machine_type_of(&IrType::Integer(amount_type))?;
                let bits = self.integer_constant(amount_machine, i128::from(integer.bits));
                let is_too_large =
                    self.builder
                        .ins()
                        .icmp(IntCC::UnsignedGreaterThanOrEqual, right, bits);
                self.trap_if(is_too_large, RuntimeTrap::ShiftTooLarge);
                Ok(match (operator, integer.is_signed) {
                    (BinaryOperator::ShiftLeft, _) => self.builder.ins().ishl(left, right),
                    (_, true) => self.builder.ins().sshr(left, right),
                    (_, false) => self.builder.ins().ushr(left, right),
                })
            }
        }
    }

    /// Граница, к которой «прилипает» результат при переполнении в режиме насыщения
    /// (те же правила, что `arithmetic::integer_binary`: ниже наименьшего — наименьшее).
    fn saturation_bound(
        &mut self,
        operator: BinaryOperator,
        left: Value,
        right: Value,
        integer: IntegerType,
        machine: types::Type,
    ) -> Value {
        let maximum = self.integer_constant(machine, integer.maximum());
        let minimum = self.integer_constant(machine, integer.minimum());
        if !integer.is_signed {
            return if operator == BinaryOperator::Subtract {
                minimum
            } else {
                maximum
            };
        }
        let zero = self.integer_constant(machine, 0);
        let goes_up = match operator {
            BinaryOperator::Add => {
                self.builder
                    .ins()
                    .icmp(IntCC::SignedGreaterThanOrEqual, right, zero)
            }
            BinaryOperator::Subtract => self.builder.ins().icmp(IntCC::SignedLessThan, right, zero),
            _ => {
                // Произведение положительно, если знаки множителей совпадают.
                let signs = self.builder.ins().bxor(left, right);
                self.builder
                    .ins()
                    .icmp(IntCC::SignedGreaterThanOrEqual, signs, zero)
            }
        };
        self.builder.ins().select(goes_up, maximum, minimum)
    }

    fn translate_compare(
        &mut self,
        comparison: Comparison,
        left: ValueId,
        right: ValueId,
    ) -> TranslationResult<Value> {
        let operand_type = self.ir_type(left).clone();
        let mut left_value = self.value(left)?;
        let mut right_value = self.value(right)?;
        match operand_type {
            IrType::Float32 | IrType::Float64 => {
                let condition = match comparison {
                    Comparison::Equal => FloatCC::Equal,
                    Comparison::NotEqual => FloatCC::NotEqual,
                    Comparison::Less => FloatCC::LessThan,
                    Comparison::LessOrEqual => FloatCC::LessThanOrEqual,
                    Comparison::Greater => FloatCC::GreaterThan,
                    Comparison::GreaterOrEqual => FloatCC::GreaterThanOrEqual,
                };
                return Ok(self.builder.ins().fcmp(condition, left_value, right_value));
            }
            IrType::Enum(layout) => {
                let has_payload = self.module.enums[layout.0]
                    .variants
                    .iter()
                    .any(|variant| !variant.payload.is_empty());
                if has_payload {
                    return Err(
                        "comparing enums with data is not supported in machine code yet"
                            .to_string(),
                    );
                }
                left_value = self.load_tag(layout, left_value);
                right_value = self.load_tag(layout, right_value);
            }
            IrType::Text => {
                if matches!(comparison, Comparison::Equal | Comparison::NotEqual) {
                    let equal = self.texts_equal(left_value, right_value);
                    return Ok(match comparison {
                        Comparison::Equal => equal,
                        _ => self.builder.ins().bxor_imm_u(equal, 1),
                    });
                }
                // Порядок: функция среды выполнения даёт −1, 0 или 1, его сравнивают с нулём.
                let order = self
                    .external
                    .text_order
                    .ok_or("the text order is not declared")?;
                let mut arguments = Vec::new();
                for handle in [left_value, right_value] {
                    arguments.push(self.builder.ins().load(
                        self.pointer,
                        memory_flags(),
                        handle,
                        0,
                    ));
                    arguments.push(
                        self.builder
                            .ins()
                            .load(types::I64, memory_flags(), handle, 8),
                    );
                }
                let call = self.builder.ins().call(order, &arguments);
                left_value = self.builder.inst_results(call)[0];
                right_value = self.builder.ins().iconst(types::I64, 0);
                let condition = match comparison {
                    Comparison::Less => IntCC::SignedLessThan,
                    Comparison::LessOrEqual => IntCC::SignedLessThanOrEqual,
                    Comparison::Greater => IntCC::SignedGreaterThan,
                    _ => IntCC::SignedGreaterThanOrEqual,
                };
                return Ok(self.builder.ins().icmp(condition, left_value, right_value));
            }
            // Векторы равны, когда равны все их числа (лишние места регистра не смотрятся);
            // `NaN` не равен ничему — как у одного дробного числа.
            IrType::Vector(lanes)
                if matches!(comparison, Comparison::Equal | Comparison::NotEqual) =>
            {
                let mut equal = None;
                for lane in 0..lanes {
                    let left_lane = self.builder.ins().extractlane(left_value, lane);
                    let right_lane = self.builder.ins().extractlane(right_value, lane);
                    let same = self
                        .builder
                        .ins()
                        .fcmp(FloatCC::Equal, left_lane, right_lane);
                    equal = Some(match equal {
                        Some(before) => self.builder.ins().band(before, same),
                        None => same,
                    });
                }
                let equal = match equal {
                    Some(equal) => equal,
                    None => self.builder.ins().iconst(types::I8, 1),
                };
                return Ok(match comparison {
                    Comparison::Equal => equal,
                    _ => self.builder.ins().bxor_imm_u(equal, 1),
                });
            }
            IrType::Integer(_) | IrType::Boolean | IrType::Pointer(_) => {}
            other => {
                return Err(format!(
                    "comparing `{other:?}` is not supported in machine code yet"
                ));
            }
        }
        let is_signed = matches!(operand_type, IrType::Integer(integer) if integer.is_signed);
        let condition = match (comparison, is_signed) {
            (Comparison::Equal, _) => IntCC::Equal,
            (Comparison::NotEqual, _) => IntCC::NotEqual,
            (Comparison::Less, true) => IntCC::SignedLessThan,
            (Comparison::Less, false) => IntCC::UnsignedLessThan,
            (Comparison::LessOrEqual, true) => IntCC::SignedLessThanOrEqual,
            (Comparison::LessOrEqual, false) => IntCC::UnsignedLessThanOrEqual,
            (Comparison::Greater, true) => IntCC::SignedGreaterThan,
            (Comparison::Greater, false) => IntCC::UnsignedGreaterThan,
            (Comparison::GreaterOrEqual, true) => IntCC::SignedGreaterThanOrEqual,
            (Comparison::GreaterOrEqual, false) => IntCC::UnsignedGreaterThanOrEqual,
        };
        Ok(self.builder.ins().icmp(condition, left_value, right_value))
    }

    // ----- Преобразования чисел (правила — `arithmetic::convert_number`) -----

    /// Равны ли два текста: одинаковое количество байтов и одинаковые байты. Сравнение
    /// идёт по 8 байт, остаток — по одному. Результат — `boolean` (байт 0 или 1).
    fn texts_equal(&mut self, left: Value, right: Value) -> Value {
        let left_count = self.builder.ins().load(types::I64, memory_flags(), left, 8);
        let right_count = self
            .builder
            .ins()
            .load(types::I64, memory_flags(), right, 8);
        let left_bytes = self
            .builder
            .ins()
            .load(self.pointer, memory_flags(), left, 0);
        let right_bytes = self
            .builder
            .ins()
            .load(self.pointer, memory_flags(), right, 0);

        let words_loop = self.builder.create_block();
        let words_body = self.builder.create_block();
        let bytes_loop = self.builder.create_block();
        let bytes_body = self.builder.create_block();
        let finished = self.builder.create_block();
        self.builder.append_block_param(words_loop, types::I64);
        self.builder.append_block_param(bytes_loop, types::I64);
        self.builder.append_block_param(finished, types::I8);

        let same_count = self
            .builder
            .ins()
            .icmp(IntCC::Equal, left_count, right_count);
        let zero = self.builder.ins().iconst(types::I64, 0);
        let not_equal = self.builder.ins().iconst(types::I8, 0);
        self.builder.ins().brif(
            same_count,
            words_loop,
            &[BlockArg::Value(zero)],
            finished,
            &[BlockArg::Value(not_equal)],
        );

        // Слова по 8 байт, пока целое слово помещается.
        self.builder.switch_to_block(words_loop);
        let position = self.builder.block_params(words_loop)[0];
        let next = self.builder.ins().iadd_imm_u(position, 8);
        let word_fits = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, next, left_count);
        self.builder.ins().brif(
            word_fits,
            words_body,
            &[],
            bytes_loop,
            &[BlockArg::Value(position)],
        );
        self.builder.switch_to_block(words_body);
        let left_word = self.load_text_part(left_bytes, position, types::I64);
        let right_word = self.load_text_part(right_bytes, position, types::I64);
        let same_word = self.builder.ins().icmp(IntCC::Equal, left_word, right_word);
        let not_equal = self.builder.ins().iconst(types::I8, 0);
        self.builder.ins().brif(
            same_word,
            words_loop,
            &[BlockArg::Value(next)],
            finished,
            &[BlockArg::Value(not_equal)],
        );

        // Оставшиеся байты по одному.
        self.builder.switch_to_block(bytes_loop);
        let position = self.builder.block_params(bytes_loop)[0];
        let inside = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, position, left_count);
        let equal = self.builder.ins().iconst(types::I8, 1);
        self.builder
            .ins()
            .brif(inside, bytes_body, &[], finished, &[BlockArg::Value(equal)]);
        self.builder.switch_to_block(bytes_body);
        let left_byte = self.load_text_part(left_bytes, position, types::I8);
        let right_byte = self.load_text_part(right_bytes, position, types::I8);
        let same_byte = self.builder.ins().icmp(IntCC::Equal, left_byte, right_byte);
        let next = self.builder.ins().iadd_imm_u(position, 1);
        let not_equal = self.builder.ins().iconst(types::I8, 0);
        self.builder.ins().brif(
            same_byte,
            bytes_loop,
            &[BlockArg::Value(next)],
            finished,
            &[BlockArg::Value(not_equal)],
        );

        self.builder.switch_to_block(finished);
        self.builder.block_params(finished)[0]
    }

    /// Часть байтов текста по смещению `position` (байты текста могут быть не выровнены).
    fn load_text_part(&mut self, bytes: Value, position: Value, part: types::Type) -> Value {
        let address = self.builder.ins().iadd(bytes, position);
        self.builder.ins().load(part, memory_flags(), address, 0)
    }

    fn translate_conversion(
        &mut self,
        value: ValueId,
        mode: ConversionMode,
        result_type: &IrType,
    ) -> TranslationResult<Value> {
        let source_type = self.ir_type(value).clone();
        let source = self.value(value)?;
        if mode == ConversionMode::Bits {
            // Регистр тот же по ширине: одна команда `movd`/`movq` или вовсе ничего.
            let target = self.machine_type_of(result_type)?;
            return Ok(self
                .builder
                .ins()
                .bitcast(target, MemFlagsData::new(), source));
        }
        let target_type = match mode {
            ConversionMode::Exact
            | ConversionMode::Wrapping
            | ConversionMode::Nearest
            | ConversionMode::Bits => result_type.clone(),
            ConversionMode::Checked(layout) => {
                let some = self.variant_index(layout, "Some")?;
                self.module.enums[layout.0].variants[some].payload[0].clone()
            }
        };
        // Команды процессора и так берут младшие биты целого и округляют до ближайшего
        // дробного: `Wrapping` и `Nearest` — это они же, без проверки «помещается».
        let (converted, fits) = self.convert_number(source, &source_type, &target_type)?;
        match mode {
            ConversionMode::Exact
            | ConversionMode::Wrapping
            | ConversionMode::Nearest
            | ConversionMode::Bits => Ok(converted),
            ConversionMode::Checked(layout) => {
                let fits = match fits {
                    Some(fits) => fits,
                    None => self.builder.ins().iconst(types::I8, 1),
                };
                self.make_option(layout, fits, converted)
            }
        }
    }

    /// Возвращает преобразованное значение и условие «помещается» (`None` — всегда).
    fn convert_number(
        &mut self,
        source: Value,
        source_type: &IrType,
        target_type: &IrType,
    ) -> TranslationResult<(Value, Option<Value>)> {
        let target_machine = self.machine_type_of(target_type)?;
        match (source_type, target_type) {
            (IrType::Integer(from), IrType::Integer(to)) => {
                let fits = self.integer_fits(source, *from, *to);
                let converted = self.resize_integer(source, *from, target_machine);
                Ok((converted, fits))
            }
            (IrType::Integer(from), IrType::Float32 | IrType::Float64) => {
                let converted = if from.is_signed {
                    self.builder.ins().fcvt_from_sint(target_machine, source)
                } else {
                    self.builder.ins().fcvt_from_uint(target_machine, source)
                };
                if from.bits == 64 {
                    // Точно, если результат меньше 2⁶³ (2⁶⁴ без знака) и обратное
                    // преобразование даёт исходное число. Большее значение — исходное
                    // число округлилось вверх за границу типа, то есть неточно.
                    let float_machine = target_machine;
                    let limit_value = if from.is_signed {
                        2f64.powi(63)
                    } else {
                        2f64.powi(64)
                    };
                    let limit = if float_machine == types::F32 {
                        self.builder.ins().f32const(limit_value as f32)
                    } else {
                        self.builder.ins().f64const(limit_value)
                    };
                    let below_limit = self.builder.ins().fcmp(FloatCC::LessThan, converted, limit);
                    let back = if from.is_signed {
                        self.builder.ins().fcvt_to_sint_sat(types::I64, converted)
                    } else {
                        self.builder.ins().fcvt_to_uint_sat(types::I64, converted)
                    };
                    let same = self.builder.ins().icmp(IntCC::Equal, back, source);
                    let fits = self.builder.ins().band(below_limit, same);
                    return Ok((converted, Some(fits)));
                }
                // Точность проверяется обратным преобразованием в 64-битное целое.
                let back = self.builder.ins().fcvt_to_sint_sat(types::I64, converted);
                let wide = if from.is_signed {
                    self.builder.ins().sextend(types::I64, source)
                } else {
                    self.builder.ins().uextend(types::I64, source)
                };
                let fits = self.builder.ins().icmp(IntCC::Equal, back, wide);
                Ok((converted, Some(fits)))
            }
            (IrType::Float32 | IrType::Float64, IrType::Integer(to)) => {
                let truncated = self.builder.ins().trunc(source);
                let float_machine = self.machine_type_of(source_type)?;
                // Верхняя граница — «максимум + 1», степень двойки: она записывается дробным
                // числом точно (сам максимум округлился бы вверх).
                let (minimum, limit) = if float_machine == types::F32 {
                    (
                        self.builder.ins().f32const(to.minimum() as f32),
                        self.builder.ins().f32const((to.maximum() + 1) as f32),
                    )
                } else {
                    (
                        self.builder.ins().f64const(to.minimum() as f64),
                        self.builder.ins().f64const((to.maximum() + 1) as f64),
                    )
                };
                // Сравнения с NaN ложны, поэтому NaN «не помещается»; бесконечность — тоже.
                let above_minimum =
                    self.builder
                        .ins()
                        .fcmp(FloatCC::GreaterThanOrEqual, truncated, minimum);
                let below_limit = self.builder.ins().fcmp(FloatCC::LessThan, truncated, limit);
                let fits = self.builder.ins().band(above_minimum, below_limit);
                // Процессор переводит дробное только в 32- или 64-битное целое: узкий тип —
                // через 32 бита и младшие биты (если число не помещается, ответ — `None`).
                let conversion_machine = if to.bits < 32 {
                    types::I32
                } else {
                    target_machine
                };
                let wide = if to.is_signed {
                    self.builder
                        .ins()
                        .fcvt_to_sint_sat(conversion_machine, truncated)
                } else {
                    self.builder
                        .ins()
                        .fcvt_to_uint_sat(conversion_machine, truncated)
                };
                let converted = if conversion_machine == target_machine {
                    wide
                } else {
                    self.builder.ins().ireduce(target_machine, wide)
                };
                Ok((converted, Some(fits)))
            }
            (IrType::Float32, IrType::Float64) => {
                Ok((self.builder.ins().fpromote(types::F64, source), None))
            }
            (IrType::Float64, IrType::Float32) => {
                let narrowed = self.builder.ins().fdemote(types::F32, source);
                // Помещается, если результат конечен или исходное уже не было конечным.
                let infinity = self.builder.ins().f32const(f32::INFINITY);
                let narrowed_absolute = self.builder.ins().fabs(narrowed);
                let narrowed_is_finite =
                    self.builder
                        .ins()
                        .fcmp(FloatCC::LessThan, narrowed_absolute, infinity);
                let wide_infinity = self.builder.ins().f64const(f64::INFINITY);
                let source_absolute = self.builder.ins().fabs(source);
                let source_is_finite =
                    self.builder
                        .ins()
                        .fcmp(FloatCC::LessThan, source_absolute, wide_infinity);
                let source_is_not_finite = {
                    let one = self.builder.ins().iconst(types::I8, 1);
                    self.builder.ins().bxor(source_is_finite, one)
                };
                let fits = self
                    .builder
                    .ins()
                    .bor(narrowed_is_finite, source_is_not_finite);
                Ok((narrowed, Some(fits)))
            }
            (from, to) if from == to => Ok((source, None)),
            (from, to) => Err(format!("converting `{from:?}` to `{to:?}`")),
        }
    }

    /// Условие «целое типа `from` помещается в `to`»; `None`, если помещается всегда.
    fn integer_fits(&mut self, source: Value, from: IntegerType, to: IntegerType) -> Option<Value> {
        let needs_lower = from.minimum() < to.minimum();
        let needs_upper = from.maximum() > to.maximum();
        if !needs_lower && !needs_upper {
            return None;
        }
        // Сравниваем в 64 битах: знаковое число — со знаком, беззнаковое — без.
        let wide = if from.bits == 64 {
            source
        } else if from.is_signed {
            self.builder.ins().sextend(types::I64, source)
        } else {
            self.builder.ins().uextend(types::I64, source)
        };
        let mut fits: Option<Value> = None;
        if needs_lower {
            // Нижняя граница нужна только у знакового источника; у цели она ≤ 0.
            let minimum = self.integer_constant(types::I64, to.minimum());
            fits = Some(
                self.builder
                    .ins()
                    .icmp(IntCC::SignedGreaterThanOrEqual, wide, minimum),
            );
        }
        if needs_upper {
            let maximum = self.integer_constant(types::I64, to.maximum());
            let condition = if from.is_signed {
                IntCC::SignedLessThanOrEqual
            } else {
                IntCC::UnsignedLessThanOrEqual
            };
            let below = self.builder.ins().icmp(condition, wide, maximum);
            fits = Some(match fits {
                Some(above) => self.builder.ins().band(above, below),
                None => below,
            });
        }
        fits
    }

    fn resize_integer(&mut self, source: Value, from: IntegerType, target: types::Type) -> Value {
        let source_bits = from.bits;
        let target_bits = target.bits();
        if source_bits == target_bits {
            source
        } else if source_bits > target_bits {
            self.builder.ins().ireduce(target, source)
        } else if from.is_signed {
            self.builder.ins().sextend(target, source)
        } else {
            self.builder.ins().uextend(target, source)
        }
    }
}

fn tag_machine_type(tag_size: u64) -> types::Type {
    match tag_size {
        1 => types::I8,
        2 => types::I16,
        _ => types::I32,
    }
}

/// Переходник для запуска из Rust (см. `define_entry_trampoline`).
pub(crate) fn build_trampoline<M: CodeModule>(
    target: &mut M,
    function: &Function,
    callee: FuncId,
    context: &mut Context,
    builder_context: &mut FunctionBuilderContext,
) -> TranslationResult<()> {
    let pointer = target.target_config().pointer_type();
    let frontend = target.target_config();
    let callee = target.declare_func_in_func(callee, &mut context.func);
    let mut builder = FunctionBuilder::new(&mut context.func, builder_context);
    let entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    let arguments_address = builder.block_params(entry)[0];
    let result_address = builder.block_params(entry)[1];

    let mut arguments = Vec::new();
    // Текстовый результат пишется прямо в буфер результата: его два слова (адрес байтов и
    // количество) — это и есть раскладка ручки текста.
    if function.return_type == IrType::Text {
        arguments.push(result_address);
    }
    let mut offset: i32 = 0;
    for parameter in &function.parameters {
        let parameter_type = function.value_type(*parameter);
        let value = match parameter_type {
            IrType::Text | IrType::Array(_) => {
                // Ручка текста — два слова буфера аргументов подряд; передаётся их адрес.
                let address = builder
                    .ins()
                    .iadd_imm_s(arguments_address, i64::from(offset));
                offset += 16;
                arguments.push(address);
                continue;
            }
            IrType::Boolean | IrType::Integer(_) => {
                let wide =
                    builder
                        .ins()
                        .load(types::I64, memory_flags(), arguments_address, offset);
                let machine = machine_type(parameter_type, pointer).expect("простой тип");
                if machine == types::I64 {
                    wide
                } else {
                    builder.ins().ireduce(machine, wide)
                }
            }
            IrType::Float64 => {
                builder
                    .ins()
                    .load(types::F64, memory_flags(), arguments_address, offset)
            }
            IrType::Float32 => {
                let wide =
                    builder
                        .ins()
                        .load(types::F64, memory_flags(), arguments_address, offset);
                builder.ins().fdemote(types::F32, wide)
            }
            _ => return Err(
                "only numbers, booleans and texts can be passed to a function started from outside"
                    .to_string(),
            ),
        };
        offset += 8;
        arguments.push(value);
    }
    let call = builder.ins().call(callee, &arguments);
    let result = builder.inst_results(call).first().copied();
    match (&function.return_type, result) {
        (IrType::Unit | IrType::Text, _) => {}
        (IrType::Float32, Some(value)) => {
            let wide = builder.ins().fpromote(types::F64, value);
            builder.ins().store(memory_flags(), wide, result_address, 0);
        }
        (IrType::Float64, Some(value)) => {
            builder
                .ins()
                .store(memory_flags(), value, result_address, 0);
        }
        (IrType::Integer(integer), Some(value)) => {
            let wide = if integer.bits == 64 {
                value
            } else if integer.is_signed {
                builder.ins().sextend(types::I64, value)
            } else {
                builder.ins().uextend(types::I64, value)
            };
            builder.ins().store(memory_flags(), wide, result_address, 0);
        }
        (IrType::Boolean, Some(value)) => {
            let wide = builder.ins().uextend(types::I64, value);
            builder.ins().store(memory_flags(), wide, result_address, 0);
        }
        _ => {
            return Err(
                "only numbers, booleans and texts can be returned to the outside".to_string(),
            );
        }
    }
    builder.ins().return_(&[]);
    builder.seal_all_blocks();
    builder.finalize(frontend);
    Ok(())
}

/// Чем заполнить новый массив региона.
#[derive(Clone, Copy)]
enum ArrayFill {
    /// Копиями одного значения (`frame.NewArray(count, initial)`).
    Repeat(Value),
    /// Элементами другого массива по этому адресу (`frame.CopyOf(array)`).
    CopyFrom(Value),
}
