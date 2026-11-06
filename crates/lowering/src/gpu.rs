//! Код видеокарты в IR (`gpu-v1.md`), путь без видеокарты: ядро выполняется на процессоре.
//!
//! `GpuArray<T>` — структура `{ регион, массив }`: память массива — свой регион ровно
//! нужной ёмкости, освобождение массива — освобождение региона. `Gpu.Run` — циклы по всем
//! потокам сетки (в порядке `index`), каждый поток — вызов функции ядра со своим
//! `GpuThread`. Свой генератор SPIR-V переводит те же функции ядер для видеокарты.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, ConversionMode, HostAccess, IntegerType,
    IrType, Operation, StructId, StructLayout, ValueId,
};
use name_resolution::Location;
use source_files::Span;
use syntax_tree::{Argument, Expression, ExpressionKind};
use type_checking::Type;

use crate::lowerer::{FunctionState, Lowerer, LoweringResult, Substitution, unsupported};

const UINT32: IrType = IrType::Integer(IntegerType {
    bits: 32,
    is_signed: false,
});

impl Lowerer<'_> {
    /// Раскладка `GpuArray<T>` (`GpuArrayAtomic<T>`, если `atomic`): регион памяти массива
    /// и сам массив. Имя структуры говорит генератору SPIR-V, что это за массив.
    pub(crate) fn gpu_array_layout(&mut self, element: IrType, atomic: bool) -> StructId {
        if let Some((_, _, id)) = self
            .gpu_array_layouts
            .iter()
            .find(|(known, is_atomic, _)| *known == element && *is_atomic == atomic)
        {
            return *id;
        }
        let id = StructId(self.module.structs.len());
        self.module.structs.push(StructLayout {
            name: if atomic { "GpuArrayAtomic" } else { "GpuArray" }.to_string(),
            fields: vec![
                ("region".to_string(), IrType::Region),
                (
                    "items".to_string(),
                    IrType::Array(Box::new(element.clone())),
                ),
            ],
        });
        self.gpu_array_layouts.push((element, atomic, id));
        id
    }

    /// Номер `uint32` → `index`.
    fn widen_index(&mut self, state: &mut FunctionState, value: ValueId) -> ValueId {
        self.append(
            state,
            Operation::Convert {
                value,
                mode: ConversionMode::Exact,
            },
            IrType::Integer(IntegerType::INDEX),
        )
    }

    /// Массив элементов значения `GpuArray`.
    pub(crate) fn gpu_items(&mut self, state: &mut FunctionState, gpu_array: ValueId) -> ValueId {
        let IrType::Struct(layout) = state.builder.value_type(gpu_array).clone() else {
            return gpu_array;
        };
        let items_type = self.module.structs[layout.0].fields[1].1.clone();
        self.append(
            state,
            Operation::ExtractField {
                value: gpu_array,
                field: 1,
            },
            items_type,
        )
    }

    /// Процессор обращается к элементам массива видеокарты: если видеокарта ещё работает
    /// с ними (запуск в пути), сначала дожидается её (`Operation::GpuHostAccess`).
    pub(crate) fn gpu_host_access(
        &mut self,
        state: &mut FunctionState,
        gpu_array: ValueId,
        mode: HostAccess,
    ) {
        let items = self.gpu_items(state, gpu_array);
        self.append(
            state,
            Operation::GpuHostAccess {
                texels: items,
                mode,
            },
            IrType::Boolean,
        );
    }

    /// Адрес элемента `array[index]` массива видеокарты (с проверкой границ).
    pub(crate) fn gpu_element_address(
        &mut self,
        state: &mut FunctionState,
        gpu_array: ValueId,
        index: ValueId,
        element_type: IrType,
    ) -> ValueId {
        let items = self.gpu_items(state, gpu_array);
        let index = self.widen_index(state, index);
        self.append(
            state,
            Operation::ArrayElementAddress {
                array: items,
                index,
            },
            IrType::pointer_to(element_type),
        )
    }

    pub(crate) fn is_gpu_array_type(&self, value_type: &Type) -> bool {
        matches!(value_type, Type::Named { symbol, .. }
            if Some(*symbol) == self.gpu_array_symbol || Some(*symbol) == self.group_values_symbol)
    }

    /// Освобождение массива видеокарты: его регион.
    pub(crate) fn release_gpu_array(&mut self, state: &mut FunctionState, gpu_array: ValueId) {
        let region = self.append(
            state,
            Operation::ExtractField {
                value: gpu_array,
                field: 0,
            },
            IrType::Region,
        );
        self.append(state, Operation::RegionRelease { region }, IrType::Unit);
    }

    /// `Gpu.NewArray`, `Gpu.Run` и методы `GpuArray` на процессоре.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lower_gpu_method(
        &mut self,
        state: &mut FunctionState,
        owner_name: &str,
        name: &str,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        match (owner_name, name) {
            ("Gpu", "NewArray") => {
                self.lower_gpu_new_array(state, arguments, expression, result_type, false)
            }
            ("Gpu", "NewArrayAtomic") => {
                self.lower_gpu_new_array(state, arguments, expression, result_type, true)
            }
            ("GpuArrayAtomic" | "GroupValues", "Count" | "Release") => self.lower_gpu_method(
                state,
                "GpuArray",
                name,
                callee,
                arguments,
                expression,
                result_type,
            ),
            ("GpuArrayAtomic", _) => self.lower_gpu_atomic_method(
                state,
                name,
                callee,
                arguments,
                expression,
                result_type,
            ),
            ("Gpu", "Run") => self.lower_gpu_run(state, arguments, expression, result_type),
            ("Gpu", "Draw") => {
                self.lower_gpu_draw(state, arguments, expression, result_type, false)
            }
            ("Gpu", "DrawWithDepth") => {
                self.lower_gpu_draw(state, arguments, expression, result_type, true)
            }
            ("Gpu", "DrawInstances") => {
                self.lower_gpu_draw(state, arguments, expression, result_type, false)
            }
            ("Gpu", "DrawInstancesWithDepth") => {
                self.lower_gpu_draw(state, arguments, expression, result_type, true)
            }
            ("Gpu", "NewDepthBuffer") => {
                self.lower_gpu_new_depth_buffer(state, arguments, expression, result_type)
            }
            ("GpuDepthBuffer", _) => {
                self.lower_gpu_depth_method(state, name, callee, arguments, expression, result_type)
            }
            ("Gpu", "NewTexture") => {
                self.lower_gpu_new_texture(state, arguments, expression, result_type, false, false)
            }
            ("Gpu", "NewTextureSrgb") => {
                self.lower_gpu_new_texture(state, arguments, expression, result_type, false, true)
            }
            ("Gpu", "NewTextureFloat") => {
                self.lower_gpu_new_texture(state, arguments, expression, result_type, true, false)
            }
            ("GpuTexture" | "GpuTextureFloat", _) => self.lower_gpu_texture_method(
                state,
                name,
                callee,
                arguments,
                expression,
                result_type,
            ),
            ("GpuArray", _) => {
                let ExpressionKind::Member { object, .. } = &callee.kind else {
                    return unsupported(callee.span, "a `GpuArray` method without a value");
                };
                let ordered: Vec<&Argument> = arguments.iter().collect();
                match name {
                    "Read" => {
                        let [index] = ordered.as_slice() else {
                            return unsupported(expression.span, "`Read` without an index");
                        };
                        let gpu_array = self.lower_expression(state, object)?;
                        let index = self.lower_expression(state, &index.value)?;
                        self.gpu_host_access(state, gpu_array, HostAccess::Read);
                        let pointer =
                            self.gpu_element_address(state, gpu_array, index, result_type.clone());
                        Ok(self.append(state, Operation::Load { pointer }, result_type))
                    }
                    "Write" => {
                        let (Some(index), Some(value)) = (
                            argument_named(arguments, 0, "index"),
                            argument_named(arguments, 1, "value"),
                        ) else {
                            return unsupported(
                                expression.span,
                                "`Write` without an index or a value",
                            );
                        };
                        let place = self.lower_place(state, object)?;
                        let gpu_type = state
                            .builder
                            .value_type(place)
                            .pointee()
                            .cloned()
                            .unwrap_or(IrType::Unit);
                        let gpu_array =
                            self.append(state, Operation::Load { pointer: place }, gpu_type);
                        let index = self.lower_expression(state, &index.value)?;
                        let value = self.lower_expression(state, &value.value)?;
                        let element_type = state.builder.value_type(value).clone();
                        self.gpu_host_access(state, gpu_array, HostAccess::Write);
                        let pointer =
                            self.gpu_element_address(state, gpu_array, index, element_type);
                        self.append(state, Operation::Store { pointer, value }, IrType::Unit);
                        Ok(self.constant(state, Constant::Unit, IrType::Unit))
                    }
                    "Count" => {
                        let gpu_array = self.lower_expression(state, object)?;
                        let items = self.gpu_items(state, gpu_array);
                        let count = self.append(
                            state,
                            Operation::ArrayCount { array: items },
                            IrType::Integer(IntegerType::INDEX),
                        );
                        // Больше 2³² − 1 элементов массив не бывает: `NewArray` берёт `uint32`.
                        Ok(self.append(
                            state,
                            Operation::Convert {
                                value: count,
                                mode: ConversionMode::Wrapping,
                            },
                            UINT32,
                        ))
                    }
                    "Release" => {
                        let gpu_array = self.lower_expression(state, object)?;
                        self.release_gpu_array(state, gpu_array);
                        Ok(self.constant(state, Constant::Unit, IrType::Unit))
                    }
                    _ => unsupported(expression.span, format!("`GpuArray.{name}`")),
                }
            }
            _ => unsupported(expression.span, format!("`{owner_name}.{name}`")),
        }
    }

    /// `counts.AddWrapping(i, 1)`, `counts.Load(i)`, `counts.ExchangeIfEqual(i, 0, 1)`:
    /// неделимая операция с элементом (с проверкой границ). Внутри ядра другие массивы
    /// потоки друг другу не показывают, поэтому порядок памяти не важен: генератор SPIR-V
    /// вправе дать самый слабый.
    fn lower_gpu_atomic_method(
        &mut self,
        state: &mut FunctionState,
        name: &str,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        use intermediate_representation::{AtomicOperation, MemoryOrdering};
        let ExpressionKind::Member { object, .. } = &callee.kind else {
            return unsupported(callee.span, "a `GpuArrayAtomic` method without a value");
        };
        let gpu_array = self.lower_expression(state, object)?;
        let IrType::Struct(layout) = state.builder.value_type(gpu_array).clone() else {
            return unsupported(callee.span, "a `GpuArrayAtomic` that is not a struct");
        };
        let IrType::Array(element) = self.module.structs[layout.0].fields[1].1.clone() else {
            return unsupported(callee.span, "a `GpuArrayAtomic` without items");
        };
        let element = *element;
        let mut values = Vec::new();
        for argument in arguments {
            values.push(self.lower_expression(state, &argument.value)?);
        }
        let Some((&index, values)) = values.split_first() else {
            return unsupported(expression.span, format!("`{name}` without an index"));
        };
        let access = if name == "Load" {
            HostAccess::Read
        } else {
            HostAccess::Write
        };
        self.gpu_host_access(state, gpu_array, access);
        let pointer = self.gpu_element_address(state, gpu_array, index, element);
        let ordering = MemoryOrdering::SequentiallyConsistent;
        let operation = match (name, values) {
            ("Load", []) => Operation::AtomicLoad { pointer, ordering },
            ("Store", [value]) => Operation::AtomicStore {
                pointer,
                value: *value,
                ordering,
            },
            ("Exchange" | "AddWrapping" | "SubtractWrapping" | "Minimum" | "Maximum", [value]) => {
                Operation::AtomicUpdate {
                    pointer,
                    operation: match name {
                        "Exchange" => AtomicOperation::Exchange,
                        "AddWrapping" => AtomicOperation::WrappingAdd,
                        "SubtractWrapping" => AtomicOperation::WrappingSubtract,
                        "Minimum" => AtomicOperation::Minimum,
                        _ => AtomicOperation::Maximum,
                    },
                    value: *value,
                    ordering,
                }
            }
            ("ExchangeIfEqual", [expected, desired]) => Operation::AtomicCompareExchange {
                pointer,
                expected: *expected,
                desired: *desired,
            },
            _ => return unsupported(expression.span, format!("`GpuArrayAtomic.{name}`")),
        };
        Ok(self.append(state, operation, result_type))
    }

    /// `Gpu.NewArray(count, initial)`: регион ровно на `count` элементов и массив в нём.
    fn lower_gpu_new_array(
        &mut self,
        state: &mut FunctionState,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
        atomic: bool,
    ) -> LoweringResult<ValueId> {
        let (Some(count), Some(initial)) = (
            argument_named(arguments, 0, "count"),
            argument_named(arguments, 1, "initial"),
        ) else {
            return unsupported(expression.span, "`Gpu.NewArray` without a count or a value");
        };
        let IrType::Enum(result_layout) = result_type else {
            return unsupported(expression.span, "`Gpu.NewArray` without a `Result`");
        };
        let count = self.lower_expression(state, &count.value)?;
        let count = self.widen_index(state, count);
        let initial_type = self.expression_type(state, &initial.value);
        let initial = self.lower_expression(state, &initial.value)?;
        let element = state.builder.value_type(initial).clone();
        let element_size = intermediate_representation::DataLayout::new(&self.module)
            .layout_of(&element)
            .size;
        let size = self.constant(
            state,
            Constant::Integer(i128::from(element_size)),
            IrType::Integer(IntegerType::INDEX),
        );
        // Слишком большой массив — остановка (переполнение размера), как у региона.
        let capacity = self.append(
            state,
            Operation::Binary {
                operator: BinaryOperator::Multiply,
                mode: ArithmeticMode::Checked,
                left: count,
                right: size,
            },
            IrType::Integer(IntegerType::INDEX),
        );
        // Регион массива — в общей памяти, если программа подключена к видеокарте.
        let region = self.append(
            state,
            Operation::RegionCreate {
                capacity,
                for_gpu: true,
            },
            IrType::Region,
        );
        let (Some(result_symbol), Some(memory_error)) =
            (self.result_symbol, self.memory_error_symbol)
        else {
            return unsupported(expression.span, "`Gpu.NewArray` without `Result`");
        };
        let Some(array_symbol) = self.array_symbol else {
            return unsupported(expression.span, "`Gpu.NewArray` without `Array`");
        };
        let allocation_type = Type::Named {
            symbol: result_symbol,
            arguments: vec![
                Type::Named {
                    symbol: array_symbol,
                    arguments: vec![initial_type],
                },
                Type::Named {
                    symbol: memory_error,
                    arguments: Vec::new(),
                },
            ],
        };
        let allocation_layout = self.enum_layout(&allocation_type, expression.span)?;
        let allocated = self.append(
            state,
            Operation::RegionAllocateArray {
                region,
                count,
                initial,
                result: allocation_layout,
            },
            IrType::Enum(allocation_layout),
        );
        // Регион ровно нужной ёмкости: выделение в нём всегда удаётся.
        let ok_index = self.result_variant(allocation_layout, "Ok");
        let items = self.append(
            state,
            Operation::ExtractVariantField {
                value: allocated,
                variant: ok_index,
                field: 0,
            },
            IrType::Array(Box::new(element.clone())),
        );
        let layout = self.gpu_array_layout(element, atomic);
        let gpu_array = self.append(
            state,
            Operation::MakeStruct {
                layout,
                fields: vec![region, items],
            },
            IrType::Struct(layout),
        );
        let ok_variant = self.result_variant(result_layout, "Ok");
        Ok(self.append(
            state,
            Operation::MakeVariant {
                layout: result_layout,
                variant: ok_variant,
                payload: vec![gpu_array],
            },
            IrType::Enum(result_layout),
        ))
    }

    /// `Gpu.Run(Kernel, countX[, countY[, countZ]], аргументы...)`: циклы по сетке
    /// потоков; каждый поток — вызов ядра со своим `GpuThread`.
    fn lower_gpu_run(
        &mut self,
        state: &mut FunctionState,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let location = Location {
            file: state.file,
            span: expression.span,
        };
        let Some(&kernel) = self.typed.gpu_runs.get(&location) else {
            return unsupported(expression.span, "`Gpu.Run` of an unknown kernel");
        };
        let group_size = self.typed.kernels.get(&kernel).cloned().unwrap_or_default();
        let dimensions = group_size.len();
        let Some(signature) = self.typed.functions.get(&kernel).cloned() else {
            return unsupported(expression.span, "`Gpu.Run` of an unknown kernel");
        };
        let function = self.request_function(kernel, &Substitution::new());
        // Число потоков по каждому измерению (недостающие — 1) и аргументы ядра.
        let mut counts = Vec::new();
        for argument in arguments.iter().skip(1).take(dimensions) {
            counts.push(self.lower_expression(state, &argument.value)?);
        }
        while counts.len() < 3 {
            counts.push(self.constant(state, Constant::Integer(1), UINT32));
        }
        let mut kernel_arguments = Vec::new();
        for (argument, parameter) in arguments
            .iter()
            .skip(1 + dimensions)
            .zip(signature.parameters.iter().skip(1))
        {
            kernel_arguments.push(self.lower_argument(
                state,
                &argument.value,
                parameter.passing,
            )?);
        }
        let span = expression.span;
        // Сначала — видеокарта, если программа к ней подключена; иначе (и в интерпретаторе)
        // то же ядро выполняется здесь, на процессоре.
        let done = self.append(
            state,
            Operation::GpuRun {
                kernel: function,
                counts: counts.clone(),
                arguments: kernel_arguments.clone(),
            },
            IrType::Boolean,
        );
        let on_processor = state.builder.create_block();
        let after = state.builder.create_block();
        state.builder.branch(done, after, on_processor, after);
        state.builder.switch_to(on_processor);
        // Ядро с обменом — функция группы (`group.rs`) на каждую группу; иначе — ядро на
        // каждый поток. Сетка делится на куски по ядрам процессора (`gpu_chunks.rs`).
        let grouped = self.typed.group_plans.contains_key(&kernel);
        self.run_kernel_on_processor(state, kernel, grouped, &counts, &kernel_arguments, span)?;
        state.builder.jump(after, Vec::new());
        state.builder.switch_to(after);
        let IrType::Enum(result_layout) = result_type else {
            return unsupported(expression.span, "`Gpu.Run` without a `Result`");
        };
        let ok_variant = self.result_variant(result_layout, "Ok");
        Ok(self.append(
            state,
            Operation::MakeVariant {
                layout: result_layout,
                variant: ok_variant,
                payload: Vec::new(),
            },
            IrType::Enum(result_layout),
        ))
    }

    pub(crate) fn u32_binary(
        &mut self,
        state: &mut FunctionState,
        operator: BinaryOperator,
        left: ValueId,
        right: ValueId,
    ) -> ValueId {
        self.append(
            state,
            Operation::Binary {
                operator,
                mode: ArithmeticMode::Checked,
                left,
                right,
            },
            UINT32,
        )
    }

    /// Цикл `for (counter in 0..count)` по `uint32`; тело строит `body`. Счётчик — параметр
    /// заголовка; блок шага передаёт ему следующее значение.
    pub(crate) fn counted_loop(
        &mut self,
        state: &mut FunctionState,
        count: ValueId,
        span: Span,
        body: &mut dyn FnMut(&mut Self, &mut FunctionState, ValueId) -> LoweringResult<()>,
    ) -> LoweringResult<()> {
        let _ = span;
        let header = state.builder.create_block();
        let counter = state.builder.add_block_parameter(header, UINT32);
        let check = state.builder.create_block();
        let inside = state.builder.create_block();
        let step = state.builder.create_block();
        let next = state.builder.add_block_parameter(step, UINT32);
        let exit = state.builder.create_block();
        let zero = self.constant(state, Constant::Integer(0), UINT32);
        state.builder.jump(header, vec![zero]);
        state.builder.switch_to(header);
        state.builder.enter_loop(check, exit, step);
        state.builder.switch_to(check);
        let more = self.append(
            state,
            Operation::Compare {
                comparison: Comparison::Less,
                left: counter,
                right: count,
            },
            IrType::Boolean,
        );
        state.builder.branch(more, inside, exit, inside);
        state.builder.switch_to(inside);
        body(self, state, counter)?;
        let one = self.constant(state, Constant::Integer(1), UINT32);
        let following = self.u32_binary(state, BinaryOperator::Add, counter, one);
        state.builder.jump(step, vec![following]);
        state.builder.switch_to(step);
        state.builder.jump(header, vec![next]);
        state.builder.switch_to(exit);
        Ok(())
    }
}

/// Аргумент по имени или по месту.
fn argument_named<'a>(
    arguments: &'a [Argument],
    position: usize,
    name: &str,
) -> Option<&'a Argument> {
    arguments
        .iter()
        .find(|argument| {
            argument
                .name
                .as_ref()
                .is_some_and(|given| given.text == name)
        })
        .or_else(|| {
            arguments
                .get(position)
                .filter(|argument| argument.name.is_none())
        })
}
