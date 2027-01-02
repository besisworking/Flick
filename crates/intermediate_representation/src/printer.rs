//! Текстовый вид IR: для отладки, тестов и команды `flick ir`.

use std::fmt::Write;

use crate::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, ConversionMode, Function, IrType, Module,
    Operation, Terminator, UnaryOperator, ValueId,
};

pub fn render_module(module: &Module) -> String {
    let mut output = String::new();
    for layout in &module.structs {
        let fields: Vec<String> = layout
            .fields
            .iter()
            .map(|(name, field_type)| format!("{name}: {}", render_type(module, field_type)))
            .collect();
        let _ = writeln!(output, "struct {} {{ {} }}", layout.name, fields.join(", "));
    }
    for layout in &module.enums {
        let variants: Vec<String> = layout
            .variants
            .iter()
            .map(|variant| {
                if variant.payload.is_empty() {
                    variant.name.clone()
                } else {
                    let payload: Vec<String> = variant
                        .payload
                        .iter()
                        .map(|payload_type| render_type(module, payload_type))
                        .collect();
                    format!("{}({})", variant.name, payload.join(", "))
                }
            })
            .collect();
        let _ = writeln!(output, "enum {} {{ {} }}", layout.name, variants.join(", "));
    }
    for function in &module.functions {
        // Пустая строка отделяет функцию от предыдущего текста.
        if !output.is_empty() {
            output.push('\n');
        }
        render_function(&mut output, module, function);
    }
    output
}

pub fn render_type(module: &Module, value_type: &IrType) -> String {
    match value_type {
        IrType::Unit => "unit".to_string(),
        IrType::Boolean => "bool".to_string(),
        IrType::Integer(integer) => integer.name(),
        IrType::Float32 => "f32".to_string(),
        IrType::Float64 => "f64".to_string(),
        IrType::Text => "text".to_string(),
        IrType::Region => "region".to_string(),
        IrType::Vector(lanes) => format!("f32x{lanes}"),
        IrType::Struct(id) => module
            .structs
            .get(id.0)
            .map_or_else(|| format!("struct{}", id.0), |layout| layout.name.clone()),
        IrType::Enum(id) => module
            .enums
            .get(id.0)
            .map_or_else(|| format!("enum{}", id.0), |layout| layout.name.clone()),
        IrType::Array(element) => format!("array<{}>", render_type(module, element)),
        IrType::Pointer(target) => format!("ptr<{}>", render_type(module, target)),
        IrType::Function(signature) => {
            let parameters: Vec<String> = signature
                .parameters
                .iter()
                .map(|parameter| render_type(module, parameter))
                .collect();
            format!(
                "fn({}) -> {}",
                parameters.join(", "),
                render_type(module, &signature.return_type)
            )
        }
    }
}

fn values(list: &[ValueId]) -> String {
    let names: Vec<String> = list.iter().map(|value| format!("v{}", value.0)).collect();
    names.join(", ")
}

fn render_function(output: &mut String, module: &Module, function: &Function) {
    let parameters: Vec<String> = function
        .parameters
        .iter()
        .map(|value| {
            format!(
                "v{}: {}",
                value.0,
                render_type(module, function.value_type(*value))
            )
        })
        .collect();
    let _ = writeln!(
        output,
        "function {}({}) -> {}",
        function.name,
        parameters.join(", "),
        render_type(module, &function.return_type)
    );
    for (index, block) in function.blocks.iter().enumerate() {
        let block_parameters: Vec<String> = block
            .parameters
            .iter()
            .map(|value| {
                format!(
                    "v{}: {}",
                    value.0,
                    render_type(module, function.value_type(*value))
                )
            })
            .collect();
        let _ = writeln!(output, "  block{index}({}):", block_parameters.join(", "));
        for instruction in &block.instructions {
            let result_type = function.value_type(instruction.result);
            let text = render_operation(module, &instruction.operation);
            if *result_type == IrType::Unit {
                let _ = writeln!(output, "    {text}");
            } else {
                let _ = writeln!(
                    output,
                    "    v{} = {text} : {}",
                    instruction.result.0,
                    render_type(module, result_type)
                );
            }
        }
        let terminator = match &block.terminator {
            Terminator::Jump { target, arguments } => {
                format!("jump block{}({})", target.0, values(arguments))
            }
            Terminator::Branch {
                condition,
                if_true,
                if_false,
            } => format!(
                "branch v{}, block{}, block{}",
                condition.0, if_true.0, if_false.0
            ),
            Terminator::Return(Some(value)) => format!("return v{}", value.0),
            Terminator::Return(None) => "return".to_string(),
            Terminator::Unreachable => "unreachable".to_string(),
            Terminator::Trap(code) => format!("trap {code:?}"),
        };
        let _ = writeln!(output, "    {terminator}");
    }
}

fn render_operation(module: &Module, operation: &Operation) -> String {
    match operation {
        Operation::Constant(constant) => match constant {
            Constant::Unit => "constant unit".to_string(),
            Constant::Boolean(value) => format!("constant {value}"),
            Constant::Integer(value) => format!("constant {value}"),
            Constant::Float(value) => format!("constant {value:?}"),
            Constant::Text(value) => format!("constant {value:?}"),
        },
        Operation::RegionMark { region } => format!("region_mark v{}", region.0),
        Operation::RegionRewind { region, mark } => {
            format!("region_rewind v{}, v{}", region.0, mark.0)
        }
        Operation::ReadBytes {
            array,
            index,
            width,
            big_endian,
        } => format!(
            "read_bytes.{}{} v{}[v{}]",
            if *big_endian { "big" } else { "little" },
            u32::from(*width) * 8,
            array.0,
            index.0
        ),
        Operation::WriteBytes {
            array,
            index,
            value,
            width,
            big_endian,
        } => format!(
            "write_bytes.{}{} v{}[v{}], v{}",
            if *big_endian { "big" } else { "little" },
            u32::from(*width) * 8,
            array.0,
            index.0,
            value.0
        ),
        Operation::Select {
            condition,
            if_true,
            if_false,
        } => format!("select v{}, v{}, v{}", condition.0, if_true.0, if_false.0),
        Operation::Unary { operator, operand } => {
            let name = match operator {
                UnaryOperator::Negate => "negate",
                UnaryOperator::BitwiseNot => "bitwise_not",
                UnaryOperator::LogicalNot => "not",
            };
            format!("{name} v{}", operand.0)
        }
        Operation::Binary {
            operator,
            mode,
            left,
            right,
        } => {
            let name = match operator {
                BinaryOperator::Add => "add",
                BinaryOperator::Subtract => "subtract",
                BinaryOperator::Multiply => "multiply",
                BinaryOperator::Divide => "divide",
                BinaryOperator::Remainder => "remainder",
                BinaryOperator::BitwiseAnd => "bitwise_and",
                BinaryOperator::BitwiseOr => "bitwise_or",
                BinaryOperator::BitwiseXor => "bitwise_xor",
                BinaryOperator::ShiftLeft => "shift_left",
                BinaryOperator::ShiftRight => "shift_right",
            };
            let mode = match mode {
                ArithmeticMode::Checked => "",
                ArithmeticMode::Wrapping => ".wrapping",
                ArithmeticMode::Saturating => ".saturating",
                ArithmeticMode::Optional(_) => ".optional",
            };
            format!("{name}{mode} v{}, v{}", left.0, right.0)
        }
        Operation::Compare {
            comparison,
            left,
            right,
        } => {
            let name = match comparison {
                Comparison::Equal => "equal",
                Comparison::NotEqual => "not_equal",
                Comparison::Less => "less",
                Comparison::LessOrEqual => "less_or_equal",
                Comparison::Greater => "greater",
                Comparison::GreaterOrEqual => "greater_or_equal",
            };
            format!("{name} v{}, v{}", left.0, right.0)
        }
        Operation::Convert { value, mode } => match mode {
            ConversionMode::Exact => format!("convert v{}", value.0),
            ConversionMode::Checked(_) => format!("try_convert v{}", value.0),
            ConversionMode::Wrapping => format!("wrapping_convert v{}", value.0),
            ConversionMode::Nearest => format!("nearest_convert v{}", value.0),
            ConversionMode::Bits => format!("bits_convert v{}", value.0),
        },
        Operation::MakeStruct { layout, fields } => format!(
            "make {} {{{}}}",
            module
                .structs
                .get(layout.0)
                .map_or("?", |layout| layout.name.as_str()),
            values(fields)
        ),
        Operation::ExtractField { value, field } => format!("field v{}.{field}", value.0),
        Operation::MakeVariant {
            layout,
            variant,
            payload,
        } => {
            let variant_name = module
                .enums
                .get(layout.0)
                .and_then(|layout| layout.variants.get(*variant))
                .map_or("?", |variant| variant.name.as_str());
            format!("variant {variant_name}({})", values(payload))
        }
        Operation::VariantTag { value } => format!("tag v{}", value.0),
        Operation::ExtractVariantField {
            value,
            variant,
            field,
        } => format!("variant_field v{}.{variant}.{field}", value.0),
        Operation::StackSlot { slot_type } => {
            format!("stack_slot {}", render_type(module, slot_type))
        }
        Operation::Load { pointer } => format!("load v{}", pointer.0),
        Operation::Store { pointer, value } => format!("store v{}, v{}", pointer.0, value.0),
        Operation::FieldAddress { pointer, field } => {
            format!("field_address v{}.{field}", pointer.0)
        }
        Operation::ArrayCount { array } => format!("array_count v{}", array.0),
        Operation::GroupTile { tile } => format!("group_tile {tile}"),
        Operation::GroupShare {
            tile,
            value,
            repeated,
        } => format!(
            "group_share{} {tile}, v{}",
            if *repeated { ".repeated" } else { "" },
            value.0
        ),
        Operation::ArrayElementAddress { array, index } => {
            format!("element_address v{}[v{}]", array.0, index.0)
        }
        Operation::ArrayElementAddressInside { array, index } => {
            format!("element_address.inside v{}[v{}]", array.0, index.0)
        }
        Operation::ArraySlice { array, start, end } => {
            format!("array_slice v{}[v{}..v{}]", array.0, start.0, end.0)
        }
        Operation::ConstantArray { elements } => {
            let elements: Vec<String> = elements
                .iter()
                .map(|value| format!("v{}", value.0))
                .collect();
            format!("constant_array [{}]", elements.join(", "))
        }
        Operation::AtomicLoad { pointer, ordering } => {
            format!("atomic_load.{ordering:?} v{}", pointer.0)
        }
        Operation::AtomicStore {
            pointer,
            value,
            ordering,
        } => format!("atomic_store.{ordering:?} v{}, v{}", pointer.0, value.0),
        Operation::AtomicUpdate {
            pointer,
            operation,
            value,
            ordering,
        } => format!(
            "atomic_update.{operation:?}.{ordering:?} v{}, v{}",
            pointer.0, value.0
        ),
        Operation::AtomicCompareExchange {
            pointer,
            expected,
            desired,
        } => format!(
            "atomic_compare_exchange v{}, expected v{}, desired v{}",
            pointer.0, expected.0, desired.0
        ),
        Operation::RegionCopyArray { region, array, .. } => {
            format!("region_copy_array v{}, v{}", region.0, array.0)
        }
        Operation::RegionGrowArray {
            region,
            array,
            count,
            ..
        } => format!(
            "region_grow_array v{}, v{}, v{}",
            region.0, array.0, count.0
        ),
        Operation::Call {
            function,
            arguments,
        } => format!(
            "call {}({})",
            module
                .functions
                .get(function.0)
                .map_or("?", |function| function.name.as_str()),
            values(arguments)
        ),
        Operation::TextByteCount { text } => format!("text_byte_count v{}", text.0),
        Operation::TextHash { text } => format!("text_hash v{}", text.0),
        Operation::TextBytes { text } => format!("text_bytes v{}", text.0),
        Operation::TextPart { text, start, end } => {
            format!("text_part v{}[v{}..v{}]", text.0, start.0, end.0)
        }
        Operation::TextFromBytes { region, bytes, .. } => {
            format!("text_from_bytes v{} in v{}", bytes.0, region.0)
        }
        Operation::TextConcatenate {
            region,
            first,
            second,
            ..
        } => format!(
            "text_concatenate v{} in v{}, v{}",
            first.0, region.0, second.0
        ),
        Operation::TextFormat {
            region,
            values,
            fraction_digits,
            ..
        } => {
            let values: Vec<String> = values
                .iter()
                .zip(fraction_digits)
                .map(|(value, digits)| match digits {
                    Some(digits) => format!("v{}:{digits}", value.0),
                    None => format!("v{}", value.0),
                })
                .collect();
            format!("text_format {} in v{}", values.join(", "), region.0)
        }
        Operation::TextParse { text, .. } => format!("text_parse v{}", text.0),
        Operation::TextTemporaryMark => "text_temporary_mark".to_string(),
        Operation::TextTemporary {
            values,
            fraction_digits,
        } => {
            let values: Vec<String> = values
                .iter()
                .zip(fraction_digits)
                .map(|(value, digits)| match digits {
                    Some(digits) => format!("v{}:{digits}", value.0),
                    None => format!("v{}", value.0),
                })
                .collect();
            format!("text_temporary {}", values.join(", "))
        }
        Operation::TextTemporaryRelease { mark } => format!("text_temporary_release v{}", mark.0),
        Operation::Print {
            value,
            fraction_digits,
            newline,
        } => {
            let name = if *newline { "print_line" } else { "print" };
            let digits = fraction_digits.map_or(String::new(), |digits| format!(":{digits}"));
            match value {
                Some(value) => format!("{name} v{}{digits}", value.0),
                None => name.to_string(),
            }
        }
        Operation::Trace { label, value } => match value {
            Some(value) => format!("trace_value v{} v{}", label.0, value.0),
            None => format!("trace_hit v{}", label.0),
        },
        Operation::Parallel { calls } => {
            let calls: Vec<String> = calls
                .iter()
                .map(|call| {
                    let name = module
                        .functions
                        .get(call.function.0)
                        .map_or("?", |function| function.name.as_str());
                    format!("{name}({})", values(&call.arguments))
                })
                .collect();
            format!("parallel {{ {} }}", calls.join("; "))
        }
        Operation::RegionCreate { capacity, for_gpu } => format!(
            "region_create{} v{}",
            if *for_gpu { ".gpu" } else { "" },
            capacity.0
        ),
        Operation::Math {
            function,
            arguments,
        } => format!("{} {}", function.name(), values(arguments)),
        Operation::MakeVector { lanes } => format!("vector {}", values(lanes)),
        Operation::ReadTimestampCounter => "read_timestamp_counter".to_string(),
        Operation::TimestampCounterFrequency => "timestamp_counter_frequency".to_string(),
        Operation::ProcessorFeatures => "processor_features".to_string(),
        Operation::PauseProcessor => "pause_processor".to_string(),
        Operation::MemoryBarrier => "memory_barrier".to_string(),
        Operation::Assembly {
            commands,
            inputs,
            outputs,
            clobbers,
        } => {
            const NAMES: [&str; 16] = [
                "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11",
                "r12", "r13", "r14", "r15",
            ];
            let name = |register: &u8| NAMES.get(usize::from(*register)).copied().unwrap_or("?");
            let operands: Vec<String> = inputs
                .iter()
                .map(|(register, value)| format!("in {} = v{}", name(register), value.0))
                .chain(
                    outputs
                        .iter()
                        .map(|(register, place)| format!("out {} -> v{}", name(register), place.0)),
                )
                .chain(
                    clobbers
                        .iter()
                        .map(|register| format!("clobber {}", name(register))),
                )
                .collect();
            let commands: Vec<String> = commands
                .iter()
                .map(|command| format!("{command:?}"))
                .collect();
            format!(
                "assembly ({}) {{ {} }}",
                operands.join(", "),
                commands.join("; ")
            )
        }
        Operation::KeepValue { value } => format!("keep v{}", value.0),
        Operation::FunctionAddress { function } => format!(
            "function_address {}",
            module
                .functions
                .get(function.0)
                .map_or("?", |function| function.name.as_str())
        ),
        Operation::InterruptEntry { function } => format!(
            "interrupt_entry {}",
            module
                .functions
                .get(function.0)
                .map_or("?", |function| function.name.as_str())
        ),
        Operation::InterruptEntryAddress { entry } => {
            format!("interrupt_entry_address v{}", entry.0)
        }
        Operation::PointerCast { pointer } => format!("pointer_cast v{}", pointer.0),
        Operation::CallIndirect { callee, arguments } => {
            format!("call_indirect v{}({})", callee.0, values(arguments))
        }
        Operation::DeviceRead { address, offset } => {
            format!("device_read v{} + {offset:#x}", address.0)
        }
        Operation::DeviceWrite {
            address,
            offset,
            value,
        } => format!("device_write v{} + {offset:#x}, v{}", address.0, value.0),
        Operation::VectorLane { vector, lane } => format!("lane v{}.{lane}", vector.0),
        Operation::ReplaceVectorLane {
            vector,
            lane,
            value,
        } => format!("replace_lane v{}.{lane}, v{}", vector.0, value.0),
        Operation::RegionRelease { region } => format!("region_release v{}", region.0),
        Operation::DmaAllocate { byte_count, .. } => format!("dma_allocate v{}", byte_count.0),
        Operation::DmaRelease { address } => format!("dma_release v{}", address.0),
        Operation::PortRead { port } => format!("port_read v{}", port.0),
        Operation::FileRead {
            region,
            path,
            contents,
            ..
        } => format!(
            "file_read{} v{} in v{}",
            match contents {
                crate::FileContents::Bytes => "",
                crate::FileContents::Text => ".text",
                crate::FileContents::Folder => ".folder",
            },
            path.0,
            region.0
        ),
        Operation::FileWrite { path, data, .. } => format!("file_write v{}, v{}", path.0, data.0),
        Operation::FileExists { path, folder } => format!(
            "file_exists{} v{}",
            if *folder { ".folder" } else { "" },
            path.0
        ),
        Operation::FileChange {
            change,
            path,
            other,
            ..
        } => match other {
            Some(other) => format!("file_{} v{}, v{}", change.name(), path.0, other.0),
            None => format!("file_{} v{}", change.name(), path.0),
        },
        Operation::ClockRead { reading } => format!("clock_read.{}", reading.name()),
        Operation::Network { request, arguments } => {
            let values: Vec<String> = arguments
                .iter()
                .map(|value| format!("v{}", value.0))
                .collect();
            format!("network_{} {}", request.name(), values.join(", "))
                .trim_end()
                .to_string()
        }
        Operation::Audio {
            request, arguments, ..
        } => {
            let values: Vec<String> = arguments
                .iter()
                .map(|value| format!("v{}", value.0))
                .collect();
            format!("audio_{} {}", request.name(), values.join(", "))
                .trim_end()
                .to_string()
        }
        Operation::Screen {
            request, arguments, ..
        } => {
            let values: Vec<String> = arguments
                .iter()
                .map(|value| format!("v{}", value.0))
                .collect();
            format!("screen_{} {}", request.name(), values.join(", "))
                .trim_end()
                .to_string()
        }
        Operation::ClockSleep { microseconds } => format!("clock_sleep v{}", microseconds.0),
        Operation::GpuHostAccess { texels, mode } => {
            format!("gpu_host_access {} v{}", mode.name(), texels.0)
        }
        Operation::GpuDraw {
            vertex,
            fragment,
            has_depth,
            float_target,
            indexed,
            arguments,
        } => {
            let name = |function: &crate::FunctionId| {
                module
                    .functions
                    .get(function.0)
                    .map_or("?", |function| function.name.as_str())
            };
            format!(
                "gpu_draw{}{}{} {}, {}({})",
                if *has_depth { ".depth" } else { "" },
                if *float_target { ".float" } else { "" },
                if *indexed { ".indexed" } else { "" },
                name(vertex),
                name(fragment),
                values(arguments)
            )
        }
        Operation::GpuRun {
            kernel,
            counts,
            arguments,
        } => format!(
            "gpu_run {}[{}]({})",
            module
                .functions
                .get(kernel.0)
                .map_or("?", |function| function.name.as_str()),
            values(counts),
            values(arguments)
        ),
        Operation::PortWrite { port, value } => format!("port_write v{}, v{}", port.0, value.0),
        Operation::RegionPartition {
            region, capacity, ..
        } => format!("region_partition v{}, capacity v{}", region.0, capacity.0),
        Operation::RegionAllocateArray {
            region,
            count,
            initial,
            ..
        } => format!(
            "region_allocate_array v{}, count v{}, initial v{}",
            region.0, count.0, initial.0
        ),
    }
}
