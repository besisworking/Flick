//! Общее состояние перевода: объявления, развёрнутые копии обобщений и перевод типов.

use std::collections::{HashMap, HashSet};

use diagnostics::{Diagnostic, codes};
use intermediate_representation::{
    Comparison, Constant, EnumId, EnumLayout, Function, FunctionBuilder, FunctionId, IntegerType,
    IrType, Module, Operation, StructId, StructLayout, Terminator, ValueId, VariantLayout,
};
use name_resolution::{Location, ProgramFile, Resolution, ResolvedProgram, SymbolId, SymbolKind};
use source_files::{FileId, Span};
use syntax_tree::{ConstantDeclaration, FunctionDeclaration, ItemKind, PassingMode};
use type_checking::{Primitive, Type, TypeParameter, TypedProgram};

/// Значения параметров типа в развёрнутой копии.
pub(crate) type Substitution = HashMap<TypeParameter, Type>;

/// Ошибка перевода: возможность языка, которую IR пока не поддерживает.
#[derive(Debug)]
pub(crate) struct Unsupported {
    pub(crate) span: Span,
    pub(crate) message: String,
}

pub(crate) type LoweringResult<T> = Result<T, Unsupported>;

pub(crate) fn unsupported<T>(span: Span, message: impl Into<String>) -> LoweringResult<T> {
    Err(Unsupported {
        span,
        message: message.into(),
    })
}

/// Где хранится локальное имя.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Local {
    /// Неизменяемое значение SSA.
    Value(ValueId),
    /// Указатель на место в памяти: изменяемая переменная или `exclusive`-параметр.
    Pointer(ValueId),
}

/// Состояние перевода одной функции.
pub(crate) struct FunctionState {
    pub(crate) builder: FunctionBuilder,
    pub(crate) file: FileId,
    pub(crate) substitution: Substitution,
    pub(crate) locals: HashMap<SymbolId, Local>,
    /// Для `break` и `continue`: куда идти дальше, куда выйти и сколько регионов было
    /// открыто до цикла (открытые внутри освобождаются при выходе).
    pub(crate) loops: Vec<(
        intermediate_representation::BlockId,
        intermediate_representation::BlockId,
        usize,
    )>,
    /// Открытые сейчас регионы, от внешнего к внутреннему. При любом выходе из блока
    /// региона (`return`, `break`, `try`) регион освобождается.
    pub(crate) regions: Vec<OpenRegion>,
    /// Тип результата функции (уже с подставленными параметрами типа).
    pub(crate) return_type: Type,
    /// Тело `test`/`benchmark`: `try` при ошибке печатает место и проваливает проверку.
    pub(crate) is_check: bool,
    /// `this` метода `cleanup`, тело которого строится: в конце освобождаются его части.
    pub(crate) cleanup_this: Option<SymbolId>,
    /// Части разбираемого значения под `_` в забирающем `match`: их освобождают после
    /// проверки шаблона ветки.
    pub(crate) wildcard_parts: Option<Vec<(ValueId, Type)>>,
    /// Функция остова ядра с обменом (`group.rs`).
    pub(crate) group: Option<crate::group::GroupState>,
    /// Функция-отрезок ядра с обменом: `return` даёт `false` («поток закончил»).
    pub(crate) in_segment: bool,
    /// В отрезке: имена потока, которые лежат в его контексте (их `let` пишет туда).
    pub(crate) context_locals: HashSet<SymbolId>,
    /// Пиксельный шейдер: скрытые параметры «как меняется вход к соседней точке» (вправо и
    /// вниз) и имя входа — для уровня детализации у `Sample…(pixel.поле)`.
    pub(crate) gradients: Option<FragmentGradients>,
    /// Место временной памяти текстов в начале функции, если в её вызовах есть тексты со
    /// значениями: выход посреди аргументов (`return`, `try`) возвращает память к нему.
    pub(crate) temporary_mark: Option<ValueId>,
    /// Специализация под захватывающую лямбду: параметр-функция заменён лямбдой; вызовы через
    /// него — прямые вызовы поднятой лямбды с захваченными значениями (скрытые параметры).
    pub(crate) lambda_call: Option<LambdaSpecialization>,
}

/// Специализация функции под захватывающую лямбду (пакет 3.2): вызовы через параметр-функцию
/// прямые, передача параметра дальше разворачивает и того, кому передают.
#[derive(Clone)]
pub(crate) struct LambdaSpecialization {
    /// Параметр-функция в объявлении этой функции, заменённый лямбдой.
    pub(crate) parameter: SymbolId,
    /// Поднятая лямбда (со скрытыми параметрами захвата).
    pub(crate) function: FunctionId,
    /// Захваченные переменные с конкретными типами (в контексте исходного вызывающего).
    pub(crate) captures: Vec<LambdaCapture>,
    /// Значения захваченного в этой копии (её скрытые параметры): указатели или значения.
    pub(crate) values: Vec<ValueId>,
}

/// Захват в специализированной копии: символ переменной, конкретный тип в контексте
/// исходного вызывающего и передача указателем (тело лямбды её меняет — `exclusive`).
#[derive(Clone)]
pub(crate) struct LambdaCapture {
    pub(crate) symbol: SymbolId,
    pub(crate) value_type: Type,
    pub(crate) is_mutated: bool,
}

/// Скорости изменения входа пиксельного шейдера: значения той же структуры, что вход,
/// — разности со следующей точкой по `x` и по `y`.
#[derive(Clone, Copy)]
pub(crate) struct FragmentGradients {
    pub(crate) across: ValueId,
    pub(crate) down: ValueId,
    pub(crate) input: SymbolId,
}

impl FunctionState {
    pub(crate) fn new(builder: FunctionBuilder, file: FileId, return_type: Type) -> Self {
        FunctionState {
            builder,
            file,
            substitution: Substitution::new(),
            locals: HashMap::new(),
            loops: Vec::new(),
            regions: Vec::new(),
            return_type,
            is_check: false,
            cleanup_this: None,
            wildcard_parts: None,
            group: None,
            in_segment: false,
            context_locals: HashSet::new(),
            gradients: None,
            temporary_mark: None,
            lambda_call: None,
        }
    }
}

struct PendingFunction {
    id: FunctionId,
    symbol: SymbolId,
    substitution: Substitution,
    lambda: Option<LambdaBinding>,
}

/// Специализация под захватывающую лямбду: (параметр-функция, поднятая лямбда,
/// захваты с конкретными типами в контексте вызывающего).
pub(crate) type LambdaBinding = (SymbolId, FunctionId, Vec<LambdaCapture>);

pub(crate) struct Lowerer<'a> {
    pub(crate) files: &'a [ProgramFile<'a>],
    pub(crate) program: &'a ResolvedProgram,
    pub(crate) typed: &'a TypedProgram,
    pub(crate) module: Module,
    pub(crate) functions: HashMap<SymbolId, (FileId, &'a FunctionDeclaration)>,
    pub(crate) constants: HashMap<SymbolId, (FileId, &'a ConstantDeclaration)>,
    function_instances: HashMap<(SymbolId, Vec<Type>), FunctionId>,
    /// Копии функций под захватывающие лямбды: (функция, аргументы типа, поднятая лямбда).
    lambda_instances: HashMap<(SymbolId, Vec<Type>, FunctionId), FunctionId>,
    pending: Vec<PendingFunction>,
    struct_instances: HashMap<(SymbolId, Vec<Type>), StructId>,
    enum_instances: HashMap<(SymbolId, Vec<Type>), EnumId>,
    pub(crate) result_symbol: Option<SymbolId>,
    pub(crate) region_symbol: Option<SymbolId>,
    pub(crate) device_registers_symbol: Option<SymbolId>,
    pub(crate) array_symbol: Option<SymbolId>,
    pub(crate) columns_symbol: Option<SymbolId>,
    /// Раскладки `Columns<T>` по раскладке элемента (`columns.rs`).
    pub(crate) columns_layouts: crate::columns::ColumnsLayouts,
    atomic_symbol: Option<SymbolId>,
    pub(crate) text_symbol: Option<SymbolId>,
    /// `text.Characters()`: тот же текст, по которому `for` идёт символами.
    pub(crate) text_characters_symbol: Option<SymbolId>,
    dma_region_symbol: Option<SymbolId>,
    pub(crate) dma_layout_id: Option<intermediate_representation::StructId>,
    pub(crate) gpu_array_symbol: Option<SymbolId>,
    pub(crate) gpu_atomic_array_symbol: Option<SymbolId>,
    pub(crate) gpu_texture_symbol: Option<SymbolId>,
    pub(crate) gpu_float_texture_symbol: Option<SymbolId>,
    pub(crate) gpu_depth_symbol: Option<SymbolId>,
    pub(crate) gpu_depth_layout: Option<StructId>,
    /// Раскладка `GpuTexture` и служебные функции текстур (`texture.rs`).
    pub(crate) gpu_texture_layout: Option<StructId>,
    pub(crate) gpu_float_texture_layout: Option<StructId>,
    pub(crate) texture_functions: HashMap<&'static str, FunctionId>,
    /// Функции рисования по парам шейдеров (`drawing.rs`).
    /// Функции рисования: шейдеры, есть ли буфер глубины, дробная ли цель.
    /// Функции рисования: (вершинный, пиксельный, с глубиной, дробная цель, по номерам).
    pub(crate) draw_functions: HashMap<(SymbolId, SymbolId, bool, bool, bool), FunctionId>,
    pub(crate) group_values_symbol: Option<SymbolId>,
    pub(crate) gpu_thread_symbol: Option<SymbolId>,
    pub(crate) memory_error_symbol: Option<SymbolId>,
    /// Раскладка `GpuArray<T>` для каждого типа элементов.
    pub(crate) gpu_array_layouts: Vec<(IrType, bool, intermediate_representation::StructId)>,
    diagnostics: Vec<Vec<Diagnostic>>,
    tests: Vec<FunctionId>,
    benchmarks: Vec<FunctionId>,
    tests_that_stop: Vec<FunctionId>,
    kernels: Vec<(FunctionId, [u32; 3])>,
    shaders: Vec<(FunctionId, intermediate_representation::ShaderStage, bool)>,
    fragment_settings: Vec<(FunctionId, syntax_tree::Blending, syntax_tree::Faces)>,
    /// Раскладка `dynamic Contract` для каждого контракта.
    pub(crate) dynamic_layouts: HashMap<SymbolId, intermediate_representation::StructId>,
    /// Переходник `dynamic` для каждого метода-реализации.
    pub(crate) dynamic_thunks: HashMap<FunctionId, FunctionId>,
    /// Переходники освобождения `dynamic` ресурсного контракта: по типу значения.
    pub(crate) dynamic_cleanups: HashMap<String, FunctionId>,
    /// Функция IR для каждой константы: её значение считает компилятор (`constants.rs`).
    constant_functions: HashMap<SymbolId, FunctionId>,
    pending_constants: Vec<(SymbolId, FunctionId)>,
    constants_to_evaluate: Vec<crate::ConstantFunction>,
    /// Ядра с обменом (`group.rs`): контексты потоков, отрезки, функции групп.
    pub(crate) group_contexts: HashMap<SymbolId, crate::group::GroupContext>,
    pub(crate) group_segments: HashMap<(SymbolId, Location), FunctionId>,
    pub(crate) group_segment_lists: HashMap<SymbolId, Vec<FunctionId>>,
    pub(crate) group_functions: HashMap<SymbolId, FunctionId>,
    /// Функции «кусок сетки» ядер (`gpu_chunks.rs`).
    pub(crate) chunk_functions: HashMap<SymbolId, FunctionId>,
    pub(crate) group_allocation_layouts: Vec<(IrType, EnumId)>,
    group_kernel_symbols: Vec<(FunctionId, SymbolId)>,
}

impl<'a> Lowerer<'a> {
    pub(crate) fn new(
        files: &'a [ProgramFile<'a>],
        program: &'a ResolvedProgram,
        typed: &'a TypedProgram,
    ) -> Self {
        let builtin = |name: &str| {
            program
                .symbols
                .iter()
                .position(|symbol| symbol.location.is_none() && symbol.name == name)
                .map(SymbolId)
        };
        Lowerer {
            files,
            program,
            typed,
            module: Module::default(),
            functions: HashMap::new(),
            constants: HashMap::new(),
            function_instances: HashMap::new(),
            lambda_instances: HashMap::new(),
            pending: Vec::new(),
            struct_instances: HashMap::new(),
            enum_instances: HashMap::new(),
            result_symbol: builtin("Result"),
            region_symbol: builtin("Region"),
            device_registers_symbol: builtin("DeviceRegisters"),
            array_symbol: builtin("Array"),
            columns_symbol: builtin("Columns"),
            columns_layouts: HashMap::new(),
            atomic_symbol: builtin("Atomic"),
            text_symbol: builtin("Text"),
            text_characters_symbol: builtin("TextCharacters"),
            dma_region_symbol: builtin("RegionDma"),
            dma_layout_id: None,
            gpu_array_symbol: builtin("GpuArray"),
            gpu_atomic_array_symbol: builtin("GpuArrayAtomic"),
            gpu_texture_symbol: builtin("GpuTexture"),
            gpu_float_texture_symbol: builtin("GpuTextureFloat"),
            gpu_depth_symbol: builtin("GpuDepthBuffer"),
            gpu_depth_layout: None,
            gpu_texture_layout: None,
            gpu_float_texture_layout: None,
            texture_functions: HashMap::new(),
            draw_functions: HashMap::new(),
            group_values_symbol: builtin("GroupValues"),
            gpu_thread_symbol: builtin("GpuThread"),
            memory_error_symbol: builtin("MemoryError"),
            gpu_array_layouts: Vec::new(),
            diagnostics: files.iter().map(|_| Vec::new()).collect(),
            tests: Vec::new(),
            benchmarks: Vec::new(),
            tests_that_stop: Vec::new(),
            kernels: Vec::new(),
            shaders: Vec::new(),
            fragment_settings: Vec::new(),
            dynamic_layouts: HashMap::new(),
            dynamic_thunks: HashMap::new(),
            dynamic_cleanups: HashMap::new(),
            constant_functions: HashMap::new(),
            pending_constants: Vec::new(),
            constants_to_evaluate: Vec::new(),
            group_contexts: HashMap::new(),
            group_segments: HashMap::new(),
            group_segment_lists: HashMap::new(),
            group_functions: HashMap::new(),
            chunk_functions: HashMap::new(),
            group_allocation_layouts: Vec::new(),
            group_kernel_symbols: Vec::new(),
        }
    }

    /// `Main`, возвращающий `Result`: компилятор добавляет «вахтёра» — функцию с тем же
    /// именем `Main` и теми же параметрами, которая зовёт исходную (переименованную) внутри,
    /// открывает `Result` и отдаёт наружу код завершения: `Ok` → 0, `Error` → печать и 1.
    /// Так наружу идёт простое число (ABI внешних возвратов), а коробка открывается внутри.
    fn wrap_result_entry(&mut self) {
        let int32 = IrType::Integer(IntegerType {
            bits: 32,
            is_signed: true,
        });
        let mut targets = Vec::new();
        for (index, function) in self.module.functions.iter().enumerate() {
            if function.name.rsplit('.').next() != Some("Main") {
                continue;
            }
            let IrType::Enum(layout) = function.return_type else {
                continue;
            };
            let variants = &self.module.enums[layout.0].variants;
            let ok = variants.iter().position(|variant| variant.name == "Ok");
            let error = variants.iter().position(|variant| variant.name == "Error");
            if let (Some(ok), Some(error)) = (ok, error) {
                targets.push((index, layout, ok, error));
            }
        }
        for (index, layout, _ok, error_index) in targets {
            let wrapper_name = self.module.functions[index].name.clone();
            let parameter_types: Vec<IrType> = self.module.functions[index]
                .parameters
                .iter()
                .map(|parameter| self.module.functions[index].value_type(*parameter).clone())
                .collect();
            self.module.functions[index].name = format!("{wrapper_name}__inner");
            let inner = FunctionId(index);

            let mut builder = FunctionBuilder::new(wrapper_name, parameter_types, int32.clone());
            let arguments: Vec<ValueId> = builder.parameters().to_vec();
            let result = builder.append(
                Operation::Call {
                    function: inner,
                    arguments,
                },
                IrType::Enum(layout),
            );
            let tag = builder.append(
                Operation::VariantTag { value: result },
                IrType::Integer(IntegerType::TAG),
            );
            let error_tag = builder.append(
                Operation::Constant(Constant::Integer(error_index as i128)),
                IrType::Integer(IntegerType::TAG),
            );
            let is_error = builder.append(
                Operation::Compare {
                    comparison: Comparison::Equal,
                    left: tag,
                    right: error_tag,
                },
                IrType::Boolean,
            );
            let error_block = builder.create_block();
            let ok_block = builder.create_block();
            builder.branch(is_error, error_block, ok_block, ok_block);
            builder.switch_to(ok_block);
            let zero = builder.append(Operation::Constant(Constant::Integer(0)), int32.clone());
            builder.terminate(Terminator::Return(Some(zero)));
            builder.switch_to(error_block);
            let message = builder.append(
                Operation::Constant(Constant::Text("Main returned an error".to_string())),
                IrType::Text,
            );
            builder.append(
                Operation::Print {
                    value: Some(message),
                    fraction_digits: None,
                    newline: true,
                },
                IrType::Unit,
            );
            let one = builder.append(Operation::Constant(Constant::Integer(1)), int32.clone());
            builder.terminate(Terminator::Return(Some(one)));
            self.module.functions.push(builder.finish());
        }
    }

    pub(crate) fn finish(mut self) -> crate::LoweredProgram {
        self.wrap_result_entry();
        for file_diagnostics in &mut self.diagnostics {
            file_diagnostics.sort_by_key(|diagnostic| diagnostic.span.start);
        }
        let group_kernels = self
            .group_kernel_symbols
            .iter()
            .map(|(kernel, symbol)| crate::GroupKernel {
                kernel: *kernel,
                tiles: self
                    .group_contexts
                    .get(symbol)
                    .map(|context| context.share_types.clone())
                    .unwrap_or_default(),
                segments: self
                    .group_segment_lists
                    .get(symbol)
                    .cloned()
                    .unwrap_or_default(),
            })
            .collect();
        crate::LoweredProgram {
            group_kernels,
            module: self.module,
            tests: self.tests,
            benchmarks: self.benchmarks,
            tests_that_stop: self.tests_that_stop,
            kernels: self.kernels,
            shaders: self.shaders,
            fragment_settings: self.fragment_settings,
            constants: self.constants_to_evaluate,
            diagnostics: self.diagnostics,
        }
    }

    pub(crate) fn resolution(&self, file: FileId, span: Span) -> Option<&'a Resolution> {
        self.program.resolutions.get(&Location { file, span })
    }

    pub(crate) fn symbol_at(&self, file: FileId, span: Span) -> Option<SymbolId> {
        match self.resolution(file, span)? {
            Resolution::Declaration(symbol) | Resolution::Reference(symbol) => Some(*symbol),
            _ => None,
        }
    }

    // ----- Объявления -----

    pub(crate) fn collect_declarations(&mut self) {
        let files = self.files;
        for (index, file) in files.iter().enumerate() {
            let file_id = FileId(index);
            if file.tree.module.is_none() {
                continue;
            }
            for item in &file.tree.items {
                match &item.kind {
                    ItemKind::Function(declaration) => self.add_function(file_id, declaration),
                    ItemKind::Extend(extend) => {
                        for method in &extend.methods {
                            if let ItemKind::Function(declaration) = &method.kind {
                                self.add_function(file_id, declaration);
                            }
                        }
                    }
                    ItemKind::Constant(declaration) => {
                        if let Some(symbol) = self.symbol_at(file_id, declaration.name.span) {
                            self.constants.insert(symbol, (file_id, declaration));
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn add_function(&mut self, file: FileId, declaration: &'a FunctionDeclaration) {
        if let Some(symbol) = self.symbol_at(file, declaration.name.span) {
            self.functions.insert(symbol, (file, declaration));
        }
    }

    /// Переводит все необобщённые функции, а затем все копии обобщённых, которые понадобились.
    pub(crate) fn lower_all(&mut self) {
        let mut roots: Vec<(FileId, Span, SymbolId)> = self
            .functions
            .iter()
            .filter(|(symbol, _)| {
                self.typed
                    .functions
                    .get(symbol)
                    .is_some_and(|signature| signature.inferred_parameters.is_empty())
            })
            .map(|(symbol, (file, declaration))| (*file, declaration.name.span, *symbol))
            .collect();
        // Порядок объявлений в исходных файлах — чтобы IR печатался предсказуемо.
        roots.sort_by_key(|(file, span, _)| (*file, span.start));
        for (_, _, symbol) in roots {
            let id = self.request_function(symbol, &Substitution::new());
            if self
                .functions
                .get(&symbol)
                .is_some_and(|(_, declaration)| declaration.expects_stop)
            {
                self.tests_that_stop.push(id);
            }
            if let Some(group_size) = self.typed.kernels.get(&symbol) {
                let mut size = [1u32; 3];
                for (axis, value) in group_size.iter().take(3).enumerate() {
                    size[axis] = *value;
                }
                self.kernels.push((id, size));
                if self.typed.group_plans.contains_key(&symbol) {
                    self.group_kernel_symbols.push((id, symbol));
                }
            }
            if let Some(stage) = self.typed.shaders.get(&symbol) {
                let stage = match stage {
                    syntax_tree::ShaderStage::Vertex => {
                        intermediate_representation::ShaderStage::Vertex
                    }
                    syntax_tree::ShaderStage::Fragment => {
                        intermediate_representation::ShaderStage::Fragment
                    }
                };
                // Третье: у вершинного — рисование копиями, у пиксельного — скрытые
                // параметры скоростей изменения входа (они есть всегда).
                let flag = match stage {
                    intermediate_representation::ShaderStage::Vertex => self.is_instanced(symbol),
                    intermediate_representation::ShaderStage::Fragment => true,
                };
                self.shaders.push((id, stage, flag));
                if let Some(shader) = self
                    .functions
                    .get(&symbol)
                    .and_then(|(_, declaration)| declaration.shader.clone())
                    && shader.stage == syntax_tree::ShaderStage::Fragment
                {
                    self.fragment_settings
                        .push((id, shader.blending, shader.faces));
                }
            }
            match self.program.symbol(symbol).kind {
                SymbolKind::Test => self.tests.push(id),
                SymbolKind::Benchmark => self.benchmarks.push(id),
                _ => {}
            }
        }
        // Константа может вызывать функции, а функция — упоминать константы.
        loop {
            if let Some(pending) = self.pending.pop() {
                self.lower_function(pending);
            } else if let Some((symbol, id)) = self.pending_constants.pop() {
                self.lower_constant_function(symbol, id);
            } else {
                break;
            }
        }
    }

    /// Функция IR константы: без параметров, возвращает значение константы.
    pub(crate) fn request_constant(&mut self, symbol: SymbolId) -> FunctionId {
        if let Some(&id) = self.constant_functions.get(&symbol) {
            return id;
        }
        let id = FunctionId(self.module.functions.len());
        self.module.functions.push(Function {
            name: format!("{}.constant", self.function_name(symbol, &[])),
            parameters: Vec::new(),
            return_type: IrType::Unit,
            blocks: Vec::new(),
            value_types: Vec::new(),
            constructs: Vec::new(),
        });
        self.constant_functions.insert(symbol, id);
        self.pending_constants.push((symbol, id));
        id
    }

    fn lower_constant_function(&mut self, symbol: SymbolId, id: FunctionId) {
        let Some(&(file, declaration)) = self.constants.get(&symbol) else {
            return;
        };
        let name = self.module.functions[id.0].name.clone();
        let constant_type = self
            .typed
            .constant_types
            .get(&symbol)
            .cloned()
            .unwrap_or(Type::Error);
        let result = (|| -> LoweringResult<Function> {
            let return_type = self.lower_type(&constant_type, declaration.name.span)?;
            let builder = FunctionBuilder::new(name.clone(), Vec::new(), return_type.clone());
            let mut state = FunctionState {
                builder,
                file,
                substitution: Substitution::new(),
                locals: HashMap::new(),
                loops: Vec::new(),
                regions: Vec::new(),
                return_type: constant_type.clone(),
                is_check: false,
                cleanup_this: None,
                wildcard_parts: None,
                group: None,
                in_segment: false,
                context_locals: HashSet::new(),
                gradients: None,
                temporary_mark: None,
                lambda_call: None,
            };
            let value = self.lower_expression(&mut state, &declaration.value)?;
            let returned = (return_type != IrType::Unit).then_some(value);
            state.builder.terminate(Terminator::Return(returned));
            Ok(state.builder.finish())
        })();
        match result {
            Ok(function) => {
                self.module.functions[id.0] = function;
                self.constants_to_evaluate.push(crate::ConstantFunction {
                    function: id,
                    file,
                    span: declaration.name.span,
                    name: declaration.name.text.clone(),
                });
            }
            Err(unsupported) => {
                self.report(file, unsupported);
                let mut builder = FunctionBuilder::new(name, Vec::new(), IrType::Unit);
                builder.terminate(Terminator::Unreachable);
                self.module.functions[id.0] = builder.finish();
            }
        }
    }

    /// Номер функции (или копии обобщённой функции) в модуле; создаёт её при первом запросе.
    pub(crate) fn request_function(
        &mut self,
        symbol: SymbolId,
        substitution: &Substitution,
    ) -> FunctionId {
        let parameters = self
            .typed
            .functions
            .get(&symbol)
            .map(|signature| signature.inferred_parameters.clone())
            .unwrap_or_default();
        let arguments: Vec<Type> = parameters
            .iter()
            .map(|parameter| substitution.get(parameter).cloned().unwrap_or(Type::Error))
            .collect();
        let key = (symbol, arguments.clone());
        if let Some(&id) = self.function_instances.get(&key) {
            return id;
        }
        let id = FunctionId(self.module.functions.len());
        self.module.functions.push(Function {
            name: self.function_name(symbol, &arguments),
            parameters: Vec::new(),
            return_type: IrType::Unit,
            blocks: Vec::new(),
            value_types: Vec::new(),
            constructs: Vec::new(),
        });
        self.function_instances.insert(key, id);
        let substitution: Substitution = parameters.into_iter().zip(arguments).collect();
        self.pending.push(PendingFunction {
            id,
            symbol,
            substitution,
            lambda: None,
        });
        id
    }

    /// Копия функции, специализированная под захватывающую лямбду: к обычным параметрам
    /// добавляются захваченные переменные (скрытые параметры), а вызовы через параметр-функцию
    /// `lambda_param` становятся прямыми вызовами поднятой лямбды `lambda_function`.
    pub(crate) fn request_function_with_lambda(
        &mut self,
        symbol: SymbolId,
        substitution: &Substitution,
        lambda_param: SymbolId,
        lambda_function: FunctionId,
        captures: &[LambdaCapture],
    ) -> LoweringResult<FunctionId> {
        let parameters = self
            .typed
            .functions
            .get(&symbol)
            .map(|signature| signature.inferred_parameters.clone())
            .unwrap_or_default();
        let arguments: Vec<Type> = parameters
            .iter()
            .map(|parameter| substitution.get(parameter).cloned().unwrap_or(Type::Error))
            .collect();
        let key = (symbol, arguments.clone(), lambda_function);
        if let Some(&id) = self.lambda_instances.get(&key) {
            return Ok(id);
        }
        let id = FunctionId(self.module.functions.len());
        self.module.functions.push(Function {
            name: format!(
                "{}$lambda{}",
                self.function_name(symbol, &arguments),
                lambda_function.0
            ),
            parameters: Vec::new(),
            return_type: IrType::Unit,
            blocks: Vec::new(),
            value_types: Vec::new(),
            constructs: Vec::new(),
        });
        self.lambda_instances.insert(key, id);
        let substitution: Substitution = parameters.into_iter().zip(arguments).collect();
        self.pending.push(PendingFunction {
            id,
            symbol,
            substitution,
            lambda: Some((lambda_param, lambda_function, captures.to_vec())),
        });
        Ok(id)
    }

    /// Тип значения-функции по её настоящей сигнатуре: у поднятой лямбды есть скрытые
    /// параметры захвата, поэтому тип берётся из функции, а не из типа параметра.
    pub(crate) fn function_value_type(&self, function: FunctionId) -> IrType {
        let target = &self.module.functions[function.0];
        IrType::Function(Box::new(intermediate_representation::FunctionPointerType {
            parameters: target
                .parameters
                .iter()
                .map(|parameter| target.value_type(*parameter).clone())
                .collect(),
            return_type: target.return_type.clone(),
        }))
    }

    /// `engine.math.Max<float32>`, `game.input.ControllerState.Press`.
    pub(crate) fn function_name(&self, symbol: SymbolId, arguments: &[Type]) -> String {
        let declaration = self.program.symbol(symbol);
        let module_path = declaration
            .module
            .map(|module| self.program.modules[module.0].path.clone());
        let mut name = match (declaration.kind, module_path) {
            (SymbolKind::Method { owner }, Some(path)) => {
                format!(
                    "{path}.{}.{}",
                    self.program.symbol(owner).name,
                    declaration.name
                )
            }
            (SymbolKind::Method { owner }, None) => {
                format!("{}.{}", self.program.symbol(owner).name, declaration.name)
            }
            (_, Some(path)) => format!("{path}.{}", declaration.name),
            (_, None) => declaration.name.clone(),
        };
        if !arguments.is_empty() {
            let arguments: Vec<String> = arguments
                .iter()
                .map(|argument| self.typed.describe_type(self.program, argument))
                .collect();
            name.push_str(&format!("<{}>", arguments.join(", ")));
        }
        name
    }

    fn report(&mut self, file: FileId, unsupported: Unsupported) {
        self.diagnostics[file.0].push(
            Diagnostic::error(
                codes::NOT_SUPPORTED_YET,
                format!("not supported by the IR yet: {}", unsupported.message),
                unsupported.span,
            )
            .with_help("the program is correct, but it cannot be compiled yet".to_string()),
        );
    }

    fn lower_function(&mut self, pending: PendingFunction) {
        let Some(&(file, declaration)) = self.functions.get(&pending.symbol) else {
            return;
        };
        let Some(signature) = self.typed.functions.get(&pending.symbol).cloned() else {
            return;
        };
        let name = self.module.functions[pending.id.0].name.clone();
        let is_fragment =
            self.typed.shaders.get(&pending.symbol) == Some(&syntax_tree::ShaderStage::Fragment);
        let result = self.lower_function_body(
            &name,
            file,
            declaration,
            &signature,
            pending.substitution,
            is_fragment,
            pending.lambda,
        );
        match result {
            Ok(function) => self.module.functions[pending.id.0] = function,
            Err(unsupported) => {
                self.report(file, unsupported);
                // Функция остаётся, но её вызов остановит программу.
                let mut builder = FunctionBuilder::new(name, Vec::new(), IrType::Unit);
                builder.terminate(Terminator::Unreachable);
                self.module.functions[pending.id.0] = builder.finish();
            }
        }
    }

    /// Лямбда lowering'ится в отдельную функцию: параметры — из типа параметра-функции,
    /// захваченные переменные — скрытые параметры после явных (читаемые значением, изменяемые
    /// телом указателем). Без захвата в вызов передаётся её адрес как значение-функция;
    /// с захватом вызываемый разворачивается под лямбду (`request_function_with_lambda`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lower_lambda_function(
        &mut self,
        file: FileId,
        parameters: &[syntax_tree::Name],
        body: &syntax_tree::LambdaBody,
        function: &type_checking::FunctionType,
        captures: &[LambdaCapture],
        substitution: &Substitution,
        span: Span,
    ) -> LoweringResult<FunctionId> {
        let id = FunctionId(self.module.functions.len());
        let name = format!("lambda${}", id.0);
        self.module.functions.push(Function {
            name: name.clone(),
            parameters: Vec::new(),
            return_type: IrType::Unit,
            blocks: Vec::new(),
            value_types: Vec::new(),
            constructs: Vec::new(),
        });
        let mut parameter_types = Vec::new();
        for (passing, parameter_type) in &function.parameters {
            parameter_types.push(passed_type(
                *passing,
                self.lower_type(parameter_type, span)?,
            ));
        }
        // Захваченные переменные — скрытые параметры после явных: читаемые значением,
        // изменяемые телом указателем (`exclusive`), чтобы изменение дошло до вызывающего.
        let declared = parameter_types.len();
        for capture in captures {
            let capture_type = self.lower_type(&capture.value_type, span)?;
            parameter_types.push(if capture.is_mutated {
                IrType::pointer_to(capture_type)
            } else {
                capture_type
            });
        }
        let ir_return_type = self.lower_type(&function.return_type, span)?;
        let builder = FunctionBuilder::new(name, parameter_types, ir_return_type);
        let all_values: Vec<ValueId> = builder.parameters().to_vec();
        let parameter_values = all_values[..declared].to_vec();
        let capture_values = all_values[declared..].to_vec();
        let mut state = FunctionState {
            builder,
            file,
            substitution: substitution.clone(),
            locals: HashMap::new(),
            loops: Vec::new(),
            regions: Vec::new(),
            return_type: function.return_type.clone(),
            is_check: false,
            cleanup_this: None,
            wildcard_parts: None,
            group: None,
            in_segment: false,
            context_locals: HashSet::new(),
            gradients: None,
            temporary_mark: None,
            lambda_call: None,
        };
        for ((parameter_name, (passing, _)), value) in parameters
            .iter()
            .zip(&function.parameters)
            .zip(parameter_values)
        {
            if let Some(symbol) = self.symbol_at(file, parameter_name.span) {
                let local = self.bind_parameter(&mut state, value, *passing);
                state.locals.insert(symbol, local);
            }
        }
        for (capture, value) in captures.iter().zip(capture_values) {
            let local = if capture.is_mutated {
                Local::Pointer(value)
            } else {
                Local::Value(value)
            };
            state.locals.insert(capture.symbol, local);
        }
        match body {
            syntax_tree::LambdaBody::Expression(expression) => {
                let value = self.lower_expression(&mut state, expression)?;
                let returned = (*state.builder.return_type() != IrType::Unit).then_some(value);
                state.builder.terminate(Terminator::Return(returned));
            }
            syntax_tree::LambdaBody::Block(block) => {
                self.lower_block(&mut state, block)?;
                if !state.builder.is_current_terminated() {
                    state.builder.terminate(Terminator::Return(None));
                }
            }
        }
        self.module.functions[id.0] = state.builder.finish();
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_function_body(
        &mut self,
        name: &str,
        file: FileId,
        declaration: &FunctionDeclaration,
        signature: &type_checking::Signature,
        substitution: Substitution,
        is_fragment: bool,
        lambda: Option<LambdaBinding>,
    ) -> LoweringResult<Function> {
        let span = declaration.name.span;
        let mut parameter_types = Vec::new();
        if let Some((passing, receiver_type)) = &signature.receiver {
            let receiver = self.lower_type(&substitute(receiver_type, &substitution), span)?;
            parameter_types.push(passed_type(*passing, receiver));
        }
        for parameter in &signature.parameters {
            let parameter_type =
                self.lower_type(&substitute(&parameter.field_type, &substitution), span)?;
            parameter_types.push(passed_type(parameter.passing, parameter_type));
        }
        let return_type = substitute(&signature.return_type, &substitution);
        let ir_return_type = self.lower_type(&return_type, span)?;
        // Пиксельный шейдер: в конце — два скрытых параметра того же типа, что вход
        // (разности входа со следующей точкой вправо и вниз).
        let declared = parameter_types.len();
        if is_fragment && let Some(input_type) = parameter_types.first().cloned() {
            parameter_types.push(input_type.clone());
            parameter_types.push(input_type);
        }
        // Специализация под захватывающую лямбду: захваченные переменные — скрытые параметры.
        let lambda_captures = lambda.as_ref().map(|(_, _, captures)| captures.clone());
        if let Some(captures) = &lambda_captures {
            for capture in captures {
                let capture_type = self.lower_type(&capture.value_type, span)?;
                parameter_types.push(if capture.is_mutated {
                    IrType::pointer_to(capture_type)
                } else {
                    capture_type
                });
            }
        }
        // Параметр-функция, заменённый лямбдой, имеет сигнатуру поднятой лямбды (со скрытыми
        // параметрами захвата): на его место передаётся её адрес, вызовы через него прямые.
        if let Some((param, lambda_function, _)) = &lambda {
            let offset = usize::from(signature.receiver.is_some());
            if let Some(position) = declaration
                .parameters
                .iter()
                .position(|parameter| self.symbol_at(file, parameter.name.span) == Some(*param))
            {
                parameter_types[offset + position] = self.function_value_type(*lambda_function);
            }
        }

        let builder = FunctionBuilder::new(name.to_string(), parameter_types, ir_return_type);
        let all_parameters: Vec<ValueId> = builder.parameters().to_vec();
        let hidden = all_parameters[declared..].to_vec();
        let parameters = all_parameters[..declared].to_vec();
        let capture_values = lambda_captures
            .as_ref()
            .map(|captures| all_parameters[all_parameters.len() - captures.len()..].to_vec())
            .unwrap_or_default();
        let mut state = FunctionState {
            builder,
            file,
            substitution,
            locals: HashMap::new(),
            loops: Vec::new(),
            regions: Vec::new(),
            return_type,
            is_check: matches!(
                declaration.kind,
                syntax_tree::FunctionKind::Test | syntax_tree::FunctionKind::Benchmark
            ),
            cleanup_this: None,
            wildcard_parts: None,
            group: None,
            in_segment: false,
            context_locals: HashSet::new(),
            gradients: None,
            temporary_mark: None,
            lambda_call: None,
        };
        if let Some((param, lambda_function, captures)) = &lambda {
            state.lambda_call = Some(LambdaSpecialization {
                parameter: *param,
                function: *lambda_function,
                captures: captures.clone(),
                values: capture_values.clone(),
            });
            for (capture, value) in captures.iter().zip(capture_values.iter().copied()) {
                let local = if capture.is_mutated {
                    Local::Pointer(value)
                } else {
                    Local::Value(value)
                };
                state.locals.insert(capture.symbol, local);
            }
        }

        let mut next_parameter = parameters.into_iter();
        if let (Some(receiver), Some((passing, _))) = (&declaration.receiver, &signature.receiver) {
            let value = next_parameter
                .next()
                .expect("параметр this есть в сигнатуре");
            if let Some(symbol) = self.symbol_at(file, receiver.span) {
                let local = self.bind_parameter(&mut state, value, *passing);
                state.locals.insert(symbol, local);
                if declaration.is_cleanup {
                    state.cleanup_this = Some(symbol);
                }
            }
        }
        let mut bound = Vec::new();
        for (parameter, info) in declaration.parameters.iter().zip(&signature.parameters) {
            let value = next_parameter
                .next()
                .expect("каждый параметр есть в сигнатуре");
            if let Some(symbol) = self.symbol_at(file, parameter.name.span) {
                let local = self.bind_parameter(&mut state, value, info.passing);
                state.locals.insert(symbol, local);
                bound.push((symbol, info.passing, value));
            }
        }
        if is_fragment
            && let ([across, down], Some(first)) =
                (hidden.as_slice(), declaration.parameters.first())
            && let Some(input) = self.symbol_at(file, first.name.span)
        {
            state.gradients = Some(FragmentGradients {
                across: *across,
                down: *down,
                input,
            });
        }
        // Ядро с обменом: на видеокарте — функция потока с остовом (`group.rs`).
        if let Some(kernel) = self.symbol_at(file, declaration.name.span)
            && self.typed.group_plans.contains_key(&kernel)
        {
            self.begin_gpu_group(&mut state, kernel, &bound, span)?;
        }

        let has_temporaries = self
            .typed
            .temporary_texts
            .range(
                Location {
                    file,
                    span: Span::new(declaration.body.span.start, declaration.body.span.start),
                }..=Location {
                    file,
                    span: Span::new(declaration.body.span.end, declaration.body.span.end),
                },
            )
            .next()
            .is_some();
        if has_temporaries {
            state.temporary_mark = Some(state.builder.append(
                intermediate_representation::Operation::TextTemporaryMark,
                IrType::Integer(intermediate_representation::IntegerType::INDEX),
            ));
        }
        self.lower_block(&mut state, &declaration.body)?;
        if !state.builder.is_current_terminated() {
            if *state.builder.return_type() == IrType::Unit {
                state.builder.terminate(Terminator::Return(None));
            } else {
                state.builder.terminate(Terminator::Unreachable);
            }
        }
        Ok(state.builder.finish())
    }

    /// `exclusive` — уже указатель; `owned` — копия в своём месте памяти (его можно менять);
    /// `shared` — просто значение.
    pub(crate) fn bind_parameter(
        &mut self,
        state: &mut FunctionState,
        value: ValueId,
        passing: Option<PassingMode>,
    ) -> Local {
        match passing {
            Some(PassingMode::Exclusive) => Local::Pointer(value),
            Some(PassingMode::Owned) => {
                let value_type = state.builder.value_type(value).clone();
                let slot = state.builder.append(
                    intermediate_representation::Operation::StackSlot {
                        slot_type: value_type.clone(),
                    },
                    IrType::pointer_to(value_type),
                );
                state.builder.append(
                    intermediate_representation::Operation::Store {
                        pointer: slot,
                        value,
                    },
                    IrType::Unit,
                );
                Local::Pointer(slot)
            }
            Some(PassingMode::Shared) | None => Local::Value(value),
        }
    }

    // ----- Типы -----

    /// Тип IR для типа языка (параметры типа уже подставлены).
    pub(crate) fn lower_type(&mut self, value_type: &Type, span: Span) -> LoweringResult<IrType> {
        match value_type {
            Type::Primitive(primitive) => match primitive {
                Primitive::Void => Ok(IrType::Unit),
                Primitive::Boolean => Ok(IrType::Boolean),
                Primitive::Int8 => Ok(IrType::integer(8, true)),
                Primitive::Int16 => Ok(IrType::integer(16, true)),
                Primitive::Int32 => Ok(IrType::integer(32, true)),
                Primitive::Int64 => Ok(IrType::integer(64, true)),
                Primitive::UInt8 => Ok(IrType::integer(8, false)),
                Primitive::UInt16 => Ok(IrType::integer(16, false)),
                Primitive::UInt32 => Ok(IrType::integer(32, false)),
                Primitive::UInt64 => Ok(IrType::integer(64, false)),
                Primitive::Index => Ok(IrType::Integer(IntegerType::INDEX)),
                Primitive::Float32 => Ok(IrType::Float32),
                Primitive::Float64 => Ok(IrType::Float64),
                Primitive::Vector2Float32 => Ok(IrType::Vector(2)),
                Primitive::Vector3Float32 => Ok(IrType::Vector(3)),
                Primitive::Vector4Float32 => Ok(IrType::Vector(4)),
            },
            Type::Named { symbol, arguments } => self.lower_named_type(*symbol, arguments, span),
            Type::Parameter(_) => unsupported(span, "a type parameter without a concrete type"),
            Type::Range(_) => unsupported(span, "a range used as a value"),
            Type::Dynamic(contract) => Ok(IrType::Struct(self.dynamic_layout(*contract, span)?)),
            Type::Function(function) => {
                let mut parameters = Vec::new();
                for (passing, parameter) in &function.parameters {
                    let parameter = self.lower_type(parameter, span)?;
                    parameters.push(passed_type(*passing, parameter));
                }
                let return_type = self.lower_type(&function.return_type, span)?;
                Ok(IrType::Function(Box::new(
                    intermediate_representation::FunctionPointerType {
                        parameters,
                        return_type,
                    },
                )))
            }
            Type::RegisterValue { block, register } => {
                match self
                    .typed
                    .registers
                    .get(block)
                    .and_then(|registers| registers.get(*register))
                {
                    Some(info) => self.lower_type(&Type::Primitive(info.value_type), span),
                    None => unsupported(span, "a value of an unknown register"),
                }
            }
            Type::Error => unsupported(span, "a value of unknown type"),
        }
    }

    fn lower_named_type(
        &mut self,
        symbol: SymbolId,
        arguments: &[Type],
        span: Span,
    ) -> LoweringResult<IrType> {
        if let Some(base) = self.typed.distinct_bases.get(&symbol) {
            let base = base.substitute_parameters(symbol, arguments);
            return self.lower_type(&base, span);
        }
        if Some(symbol) == self.text_symbol || Some(symbol) == self.text_characters_symbol {
            return Ok(IrType::Text);
        }
        if Some(symbol) == self.region_symbol {
            return Ok(IrType::Region);
        }
        if Some(symbol) == self.columns_symbol {
            let IrType::Struct(element) = self.lower_type(&arguments[0], span)? else {
                return unsupported(span, "`Columns` of a value that is not a struct");
            };
            return Ok(IrType::Struct(self.columns_layout(element)));
        }
        if Some(symbol) == self.dma_region_symbol {
            return Ok(IrType::Struct(self.dma_layout()));
        }
        if Some(symbol) == self.gpu_array_symbol || Some(symbol) == self.gpu_atomic_array_symbol {
            let element = self.lower_type(&arguments[0], span)?;
            let atomic = Some(symbol) == self.gpu_atomic_array_symbol;
            return Ok(IrType::Struct(self.gpu_array_layout(element, atomic)));
        }
        if Some(symbol) == self.gpu_texture_symbol {
            return Ok(IrType::Struct(self.gpu_texture_layout()));
        }
        if Some(symbol) == self.gpu_float_texture_symbol {
            return Ok(IrType::Struct(self.gpu_float_texture_layout()));
        }
        if Some(symbol) == self.gpu_depth_symbol {
            return Ok(IrType::Struct(self.gpu_depth_layout()));
        }
        // Значения группы — массив (общая память группы на видеокарте).
        if Some(symbol) == self.group_values_symbol {
            let element = self.lower_type(&arguments[0], span)?;
            return Ok(IrType::Array(Box::new(element)));
        }
        // Регистры устройства — адрес начала их блока.
        if Some(symbol) == self.device_registers_symbol {
            return Ok(IrType::Integer(IntegerType::INDEX));
        }
        if Some(symbol) == self.array_symbol {
            let element = self.lower_type(&arguments[0], span)?;
            return Ok(IrType::Array(Box::new(element)));
        }
        // `Atomic<T>` — адрес ячейки в регионе.
        if Some(symbol) == self.atomic_symbol {
            let element = self.lower_type(&arguments[0], span)?;
            return Ok(IrType::pointer_to(element));
        }
        if self.typed.struct_fields.contains_key(&symbol) {
            return Ok(IrType::Struct(
                self.struct_instance(symbol, arguments, span)?,
            ));
        }
        if self.typed.enum_variants.contains_key(&symbol) || Some(symbol) == self.result_symbol {
            return Ok(IrType::Enum(self.enum_instance(symbol, arguments, span)?));
        }
        let name = &self.program.symbol(symbol).name;
        unsupported(span, format!("type `{name}`"))
    }

    fn type_display(&self, symbol: SymbolId, arguments: &[Type]) -> String {
        let declaration = self.program.symbol(symbol);
        let mut name = match declaration.module {
            Some(module) => format!(
                "{}.{}",
                self.program.modules[module.0].path, declaration.name
            ),
            None => declaration.name.clone(),
        };
        if !arguments.is_empty() {
            let arguments: Vec<String> = arguments
                .iter()
                .map(|argument| self.typed.describe_type(self.program, argument))
                .collect();
            name.push_str(&format!("<{}>", arguments.join(", ")));
        }
        name
    }

    pub(crate) fn struct_instance(
        &mut self,
        symbol: SymbolId,
        arguments: &[Type],
        span: Span,
    ) -> LoweringResult<StructId> {
        let key = (symbol, arguments.to_vec());
        if let Some(&id) = self.struct_instances.get(&key) {
            return Ok(id);
        }
        let id = StructId(self.module.structs.len());
        self.module.structs.push(StructLayout {
            name: self.type_display(symbol, arguments),
            fields: Vec::new(),
        });
        self.struct_instances.insert(key, id);
        let fields = self.typed.struct_fields[&symbol].clone();
        let mut lowered = Vec::new();
        for field in fields {
            let field_type = field.field_type.substitute_parameters(symbol, arguments);
            lowered.push((
                field.name.unwrap_or_default(),
                self.lower_type(&field_type, span)?,
            ));
        }
        self.module.structs[id.0].fields = lowered;
        Ok(id)
    }

    pub(crate) fn enum_instance(
        &mut self,
        symbol: SymbolId,
        arguments: &[Type],
        span: Span,
    ) -> LoweringResult<EnumId> {
        let key = (symbol, arguments.to_vec());
        if let Some(&id) = self.enum_instances.get(&key) {
            return Ok(id);
        }
        let id = EnumId(self.module.enums.len());
        self.module.enums.push(EnumLayout {
            name: self.type_display(symbol, arguments),
            variants: Vec::new(),
        });
        self.enum_instances.insert(key, id);

        let mut variants = Vec::new();
        if Some(symbol) == self.result_symbol {
            // `Result<T, E>`: варианты `Ok(T)` и `Error(E)`; у `Result<void, E>` вариант `Ok` пуст.
            let value = self.lower_type(&arguments[0], span)?;
            let error = self.lower_type(&arguments[1], span)?;
            let ok_payload = if value == IrType::Unit {
                Vec::new()
            } else {
                vec![value]
            };
            variants.push(VariantLayout {
                name: "Ok".to_string(),
                payload: ok_payload,
            });
            variants.push(VariantLayout {
                name: "Error".to_string(),
                payload: vec![error],
            });
        } else {
            for variant in self.typed.enum_variants[&symbol].clone() {
                let mut payload = Vec::new();
                for field in &variant.payload {
                    let field_type = field.field_type.substitute_parameters(symbol, arguments);
                    payload.push(self.lower_type(&field_type, span)?);
                }
                variants.push(VariantLayout {
                    name: variant.name.clone(),
                    payload,
                });
            }
        }
        self.module.enums[id.0].variants = variants;
        Ok(id)
    }

    /// Номер варианта `Ok` или `Error` в раскладке `Result`.
    pub(crate) fn result_variant(&self, layout: EnumId, name: &str) -> usize {
        self.module.enums[layout.0]
            .variants
            .iter()
            .position(|variant| variant.name == name)
            .unwrap_or(0)
    }
}

/// Тип параметра в IR: `exclusive` передаётся указателем.
pub(crate) fn passed_type(passing: Option<PassingMode>, value_type: IrType) -> IrType {
    if passing == Some(PassingMode::Exclusive) {
        IrType::pointer_to(value_type)
    } else {
        value_type
    }
}

/// Подставляет значения параметров типа развёрнутой копии.
pub(crate) fn substitute(value_type: &Type, substitution: &Substitution) -> Type {
    match value_type {
        Type::Parameter(parameter) => substitution
            .get(parameter)
            .cloned()
            .unwrap_or_else(|| value_type.clone()),
        Type::Named { symbol, arguments } => Type::Named {
            symbol: *symbol,
            arguments: arguments
                .iter()
                .map(|argument| substitute(argument, substitution))
                .collect(),
        },
        Type::Range(bound) => Type::Range(Box::new(substitute(bound, substitution))),
        Type::Function(function) => Type::Function(Box::new(type_checking::FunctionType {
            effects: function.effects,
            parameters: function
                .parameters
                .iter()
                .map(|(passing, parameter)| (*passing, substitute(parameter, substitution)))
                .collect(),
            return_type: substitute(&function.return_type, substitution),
        })),
        _ => value_type.clone(),
    }
}

/// Открытый регион блока `region`: свой (память у системы, освобождается) или кусок
/// другого (`in frame`: при выходе тот возвращается к отметке).
#[derive(Debug, Clone, Copy)]
pub(crate) enum OpenRegion {
    Own(ValueId),
    Inside { parent: ValueId, mark: ValueId },
}
