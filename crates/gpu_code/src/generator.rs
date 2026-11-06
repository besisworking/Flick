//! Перевод IR в SPIR-V: типы, константы, функции, точки входа ядер.

use std::collections::{HashMap, HashSet};

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, BlockId, Comparison, Constant, Construct, ConversionMode,
    DataLayout, EnumId, Function, FunctionId, GroupKernel, IntegerType, IrType, MathFunction,
    Module, Operation, ShaderStage, StructId, Terminator, TrapCode, UnaryOperator, ValueId, srgb,
    texture_functions,
};

use crate::spirv::{built_in, decoration, glsl, image, instruction, op, storage, string_words};
use crate::{
    ArrayBinding, GpuProgram, KernelInterface, SHADER_PUSH_LIMIT, Sampling, ShaderInterface,
    ShaderSlot, TextureBinding, trap_codes,
};

/// Тип SPIR-V (ключ, чтобы не объявлять один тип дважды).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TypeKey {
    Void,
    Bool,
    Int {
        signed: bool,
    },
    Float,
    Vector(u8),
    /// Структура IR внутри кода видеокарты (без раскладки в памяти).
    Struct(StructId),
    /// Та же структура в памяти, общей с процессором: поля со смещениями процессора.
    ExternalStruct(StructId),
    /// Перечисление IR: `{ номер варианта, данные всех вариантов подряд }`.
    Enum(EnumId),
    RuntimeArray {
        element: u32,
        stride: u32,
    },
    /// Массив постоянной длины (общая память группы).
    FixedArray {
        element: u32,
        length: u32,
    },
    /// Блок буфера: `{ T data[] }`.
    BufferBlock {
        array: u32,
    },
    /// Буфер ловушек: `{ код, номер потока }`.
    TrapBlock,
    /// Константы запуска ядра (по номеру ядра).
    PushBlock(usize),
    /// Двумерная картинка `float`: для чтения через сэмплер или для хранения (`Rgba8`,
    /// у дробной текстуры — `Rgba32f`).
    Image {
        storage: bool,
        float: bool,
    },
    /// Картинка со сэмплером.
    SampledImage,
    /// Вектор из двух `int32` (координаты точки картинки).
    IntVector2,
    Pointer {
        class: u32,
        pointee: u32,
    },
    Function {
        result: u32,
        parameters: Vec<u32>,
    },
}

/// Значение IR в коде SPIR-V.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Value {
    Id(u32),
    /// `void`: значения нет.
    Unit,
    /// Указатель и его класс памяти.
    Pointer {
        id: u32,
        class: u32,
    },
    /// Массив видеокарты (номер привязки) или указатель на него (`exclusive`-параметр).
    Buffer(usize),
    BufferPointer(usize),
    /// Элементы массива видеокарты.
    Items(usize),
    /// Общая память группы (номер в `Generator::tiles`).
    GroupTile(usize),
    /// Текстура (номер в `Generator::textures`) или указатель на неё (`exclusive`).
    Texture(usize),
    TexturePointer(usize),
}

/// Как точка входа получает параметр после `GpuThread`.
#[derive(Debug, Clone, Copy)]
enum ParameterKind {
    /// Массив: номер буфера, передан ли указателем.
    Buffer(usize, bool),
    /// Текстура: номер в `Generator::textures`, передана ли указателем (`exclusive`).
    Texture(usize, bool),
    /// Значение из констант запуска.
    Value,
}

/// Переменная текстуры (`UniformConstant`): картинка хранения или со сэмплером.
#[derive(Debug, Clone)]
struct TextureVariable {
    variable: u32,
    storage: bool,
    float: bool,
    /// Точка входа и привязка (чтобы вписать сэмплер в описание точки входа).
    entry: String,
    binding: u32,
    /// Как текстуру читают по координатам (`None` — не читают).
    sampling: Option<Sampling>,
    /// Бит записываемой текстуры `GpuTexture` в слове sRGB ядра.
    srgb_bit: Option<u32>,
}

/// Ядро с обменом в своей функции: первая общая память ядра среди `Generator::tiles` и номер
/// потока в группе.
#[derive(Debug, Clone, Copy)]
struct GroupEmission {
    tile_base: usize,
    local_index: u32,
}

/// Общая память группы: переменная, тип значения, число ячеек (потоков группы).
#[derive(Debug, Clone)]
struct GroupTileVariable {
    variable: u32,
    element: IrType,
    count: u32,
}

/// Буфер массива в точке входа: переменная и тип элемента.
#[derive(Debug, Clone)]
struct Buffer {
    variable: u32,
    element: IrType,
}

/// Состояние перевода одной функции.
struct FunctionState<'f> {
    function: &'f Function,
    values: HashMap<ValueId, Value>,
    /// Переменные функции (`OpVariable`): стоят в начале входного блока.
    variables: Vec<u32>,
    /// Метка каждого блока IR и метка, которой блок кончается (после разбиений).
    labels: Vec<u32>,
    exit_labels: Vec<u32>,
    /// Слова каждого блока IR (без метки и `OpPhi`).
    bodies: Vec<Vec<u32>>,
    /// Входящие переходы в блок: значения его параметров и метка, откуда пришли.
    incoming: Vec<Vec<(Vec<u32>, u32)>>,
    /// Ид параметров блоков: `OpPhi`.
    block_parameters: Vec<Vec<(u32, u32)>>,
    constructs: HashMap<BlockId, Construct>,
    /// Буферы точки входа (у обычной функции массивов нет).
    buffers: Vec<Buffer>,
    /// Функция ядра с обменом.
    group: Option<GroupEmission>,
    /// Тип результата функции (ид) — для `OpReturnValue` после ловушки.
    return_type: Option<u32>,
    /// Слова текущего блока и его текущая метка.
    words: Vec<u32>,
    label: u32,
}

/// Возможность и режим точки входа из `SPV_KHR_float_controls`.
const SIGNED_ZERO_INF_NAN_PRESERVE: u32 = 4466;
const SIGNED_ZERO_INF_NAN_PRESERVE_MODE: u32 = 4461;

pub(crate) struct Generator<'m> {
    module: &'m Module,
    layout: DataLayout,
    next_id: u32,
    capabilities: Vec<u32>,
    imports: Vec<u32>,
    memory_model: Vec<u32>,
    entry_points: Vec<u32>,
    execution_modes: Vec<u32>,
    names: Vec<u32>,
    annotations: Vec<u32>,
    globals: Vec<u32>,
    functions: Vec<u32>,
    glsl: u32,
    types: HashMap<TypeKey, u32>,
    constants: HashMap<(u32, u32), u32>,
    undefined: HashMap<u32, u32>,
    function_ids: HashMap<FunctionId, u32>,
    pending: Vec<FunctionId>,
    emitted: HashSet<FunctionId>,
    /// Была ли ловушка (переменная потока) и номер потока для записи ловушки.
    trapped: u32,
    thread_index: u32,
    /// Буфер ловушек: `{ код, номер потока }`.
    trap_buffer: u32,
    /// Ядра с обменом и все их отрезки.
    groups: HashMap<FunctionId, GroupKernel>,
    segments: HashSet<FunctionId>,
    /// Общая память групп всех ядер.
    tiles: Vec<GroupTileVariable>,
    /// Жив ли поток ядра с обменом (не закончил и без ловушки) — переменная потока.
    active: u32,
    /// Слово «какие записываемые текстуры ядра — sRGB» (переменная потока; 0 — ещё нет).
    srgb_mask: u32,
    /// Есть пиксельный шейдер со скоростями изменения входа (`DerivativeControl`).
    uses_derivatives: bool,
    /// Отрезок: что из его параметров — массивы и общая память ядра (их не передают), и
    /// буферы ядра.
    segment_bindings: HashMap<FunctionId, (Vec<Option<Value>>, Vec<Buffer>)>,
    null_constants: HashMap<u32, u32>,
    /// Текстуры всех точек входа.
    textures: Vec<TextureVariable>,
    /// Функция точного остатка `float32` (`remainder_function`), если уже построена.
    remainder: Option<u32>,
    /// Где в константах рисунка начинаются значения пиксельных шейдеров: сразу за самым
    /// большим блоком вершинного шейдера программы (выравнивание 16).
    fragment_push_start: u64,
}

type Result<T> = std::result::Result<T, String>;

const INDEX: IntegerType = IntegerType::INDEX;

impl<'m> Generator<'m> {
    pub(crate) fn new(module: &'m Module) -> Self {
        let mut generator = Generator {
            module,
            layout: DataLayout::new(module),
            next_id: 1,
            capabilities: Vec::new(),
            imports: Vec::new(),
            memory_model: Vec::new(),
            entry_points: Vec::new(),
            execution_modes: Vec::new(),
            names: Vec::new(),
            annotations: Vec::new(),
            globals: Vec::new(),
            functions: Vec::new(),
            glsl: 0,
            types: HashMap::new(),
            constants: HashMap::new(),
            undefined: HashMap::new(),
            function_ids: HashMap::new(),
            pending: Vec::new(),
            emitted: HashSet::new(),
            trapped: 0,
            thread_index: 0,
            trap_buffer: 0,
            groups: HashMap::new(),
            segments: HashSet::new(),
            tiles: Vec::new(),
            active: 0,
            srgb_mask: 0,
            uses_derivatives: false,
            segment_bindings: HashMap::new(),
            null_constants: HashMap::new(),
            textures: Vec::new(),
            remainder: None,
            fragment_push_start: SHADER_PUSH_LIMIT,
        };
        // Shader; модель памяти Logical GLSL450; набор математики GLSL.std.450.
        instruction(&mut generator.capabilities, op::CAPABILITY, &[1]);
        // Дробные — строго по IEEE 754, как на процессоре: без этого режима Vulkan разрешает
        // драйверу не различать `±0` и не сохранять NaN и бесконечности. Режим ставится
        // каждой точке входа (`SignedZeroInfNanPreserve 32`).
        instruction(
            &mut generator.capabilities,
            op::CAPABILITY,
            &[SIGNED_ZERO_INF_NAN_PRESERVE],
        );
        instruction(
            &mut generator.imports,
            op::EXTENSION,
            &string_words("SPV_KHR_float_controls"),
        );
        generator.glsl = generator.new_id();
        let mut operands = vec![generator.glsl];
        operands.extend(string_words("GLSL.std.450"));
        instruction(&mut generator.imports, op::EXT_INST_IMPORT, &operands);
        instruction(&mut generator.memory_model, op::MEMORY_MODEL, &[0, 1]);
        generator
    }

    /// `OpExecutionMode точка SignedZeroInfNanPreserve 32`: `±0`, NaN и бесконечности
    /// `float32` сохраняются (см. `new`).
    fn preserve_float_rules(&mut self, entry: u32) {
        instruction(
            &mut self.execution_modes,
            op::EXECUTION_MODE,
            &[entry, SIGNED_ZERO_INF_NAN_PRESERVE_MODE, 32],
        );
    }

    fn new_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub(crate) fn generate(
        mut self,
        kernels: &[(FunctionId, [u32; 3])],
        shaders: &[(FunctionId, ShaderStage, bool)],
        groups: &[GroupKernel],
    ) -> Result<GpuProgram> {
        self.declare_trap_state();
        for group in groups {
            self.segments.extend(group.segments.iter().copied());
            self.groups.insert(group.kernel, group.clone());
        }
        let mut interfaces = Vec::new();
        for (index, (kernel, group_size)) in kernels.iter().enumerate() {
            interfaces.push(self.emit_kernel(index, *kernel, *group_size)?);
        }
        // Сначала вершинные шейдеры: их самый большой блок значений решает, где начнутся
        // значения пиксельных.
        let mut emitted: Vec<Option<ShaderInterface>> = vec![None; shaders.len()];
        let mut vertex_end = 0;
        for (index, (shader, stage, instanced)) in shaders.iter().enumerate() {
            if *stage == ShaderStage::Vertex {
                let interface =
                    self.emit_shader(kernels.len() + index, *shader, *stage, *instanced)?;
                vertex_end = vertex_end.max(u64::from(interface.push_constant_size));
                emitted[index] = Some(interface);
            }
        }
        self.fragment_push_start = vertex_end.max(16).next_multiple_of(16);
        for (index, (shader, stage, instanced)) in shaders.iter().enumerate() {
            if *stage != ShaderStage::Vertex {
                emitted[index] =
                    Some(self.emit_shader(kernels.len() + index, *shader, *stage, *instanced)?);
            }
        }
        let mut shader_interfaces: Vec<ShaderInterface> = emitted.into_iter().flatten().collect();
        let shader_push_split = self.fragment_push_start as u32;
        let shader_push_end = shader_interfaces
            .iter()
            .map(|interface| interface.push_constant_size)
            .max()
            .unwrap_or(0)
            .max(shader_push_split + 4);
        while let Some(function) = self.pending.pop() {
            if self.emitted.insert(function) {
                self.emit_function(function)?;
            }
        }
        // Сэмплеры привязок — по тому, как их прочитали.
        for texture in &self.textures {
            let Some(sampling) = texture.sampling else {
                continue;
            };
            let bindings = interfaces
                .iter_mut()
                .filter(|interface| interface.name == texture.entry)
                .flat_map(|interface| interface.textures.iter_mut())
                .chain(
                    shader_interfaces
                        .iter_mut()
                        .filter(|interface| interface.name == texture.entry)
                        .flat_map(|interface| interface.textures.iter_mut()),
                );
            for binding in bindings {
                if binding.binding == texture.binding {
                    binding.sampling = sampling;
                }
            }
        }
        if !self.textures.is_empty() {
            instruction(
                &mut self.capabilities,
                op::CAPABILITY,
                &[image::IMAGE_QUERY_CAPABILITY],
            );
        }
        if self.uses_derivatives {
            instruction(
                &mut self.capabilities,
                op::CAPABILITY,
                &[image::DERIVATIVE_CONTROL_CAPABILITY],
            );
        }
        let mut words = vec![0x0723_0203, 0x0001_0300, 0, self.next_id, 0];
        for section in [
            &self.capabilities,
            &self.imports,
            &self.memory_model,
            &self.entry_points,
            &self.execution_modes,
            &self.names,
            &self.annotations,
            &self.globals,
            &self.functions,
        ] {
            words.extend_from_slice(section);
        }
        Ok(GpuProgram {
            words,
            kernels: interfaces,
            shaders: shader_interfaces,
            shader_push_split,
            shader_push_end,
        })
    }

    // ----- Типы и константы -----

    fn type_id(&mut self, key: TypeKey) -> u32 {
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.new_id();
        match &key {
            TypeKey::Void => instruction(&mut self.globals, op::TYPE_VOID, &[id]),
            TypeKey::Bool => instruction(&mut self.globals, op::TYPE_BOOL, &[id]),
            TypeKey::Int { signed } => {
                instruction(
                    &mut self.globals,
                    op::TYPE_INT,
                    &[id, 32, u32::from(*signed)],
                );
            }
            TypeKey::Float => instruction(&mut self.globals, op::TYPE_FLOAT, &[id, 32]),
            TypeKey::Vector(lanes) => {
                let float = self.type_id(TypeKey::Float);
                instruction(
                    &mut self.globals,
                    op::TYPE_VECTOR,
                    &[id, float, u32::from(*lanes)],
                );
            }
            TypeKey::FixedArray { element, length } => {
                let length = self.uint_constant(*length);
                instruction(&mut self.globals, op::TYPE_ARRAY, &[id, *element, length]);
            }
            TypeKey::RuntimeArray { element, stride } => {
                instruction(&mut self.globals, op::TYPE_RUNTIME_ARRAY, &[id, *element]);
                instruction(
                    &mut self.annotations,
                    op::DECORATE,
                    &[id, decoration::ARRAY_STRIDE, *stride],
                );
            }
            TypeKey::BufferBlock { array } => {
                instruction(&mut self.globals, op::TYPE_STRUCT, &[id, *array]);
                instruction(
                    &mut self.annotations,
                    op::DECORATE,
                    &[id, decoration::BLOCK],
                );
                instruction(
                    &mut self.annotations,
                    op::MEMBER_DECORATE,
                    &[id, 0, decoration::OFFSET, 0],
                );
            }
            TypeKey::TrapBlock => {
                let word = self.type_id(TypeKey::Int { signed: false });
                instruction(&mut self.globals, op::TYPE_STRUCT, &[id, word, word]);
                instruction(
                    &mut self.annotations,
                    op::DECORATE,
                    &[id, decoration::BLOCK],
                );
                for (member, offset) in [(0, 0), (1, 4)] {
                    instruction(
                        &mut self.annotations,
                        op::MEMBER_DECORATE,
                        &[id, member, decoration::OFFSET, offset],
                    );
                }
            }
            TypeKey::Pointer { class, pointee } => {
                instruction(&mut self.globals, op::TYPE_POINTER, &[id, *class, *pointee]);
            }
            TypeKey::Image {
                storage,
                float: is_float,
            } => {
                let float = self.type_id(TypeKey::Float);
                // Глубины нет, не массив, не мультисэмпл; читается сэмплером (1) или
                // хранится (2) в формате `Rgba8` (`Rgba32f`).
                let (sampled, format) = match (*storage, *is_float) {
                    (true, false) => (2, image::FORMAT_RGBA8),
                    (true, true) => (2, image::FORMAT_RGBA32F),
                    (false, _) => (1, 0),
                };
                instruction(
                    &mut self.globals,
                    op::TYPE_IMAGE,
                    &[id, float, image::DIMENSION_2D, 0, 0, 0, sampled, format],
                );
            }
            TypeKey::SampledImage => {
                let image_type = self.type_id(TypeKey::Image {
                    storage: false,
                    float: false,
                });
                instruction(&mut self.globals, op::TYPE_SAMPLED_IMAGE, &[id, image_type]);
            }
            TypeKey::IntVector2 => {
                let int = self.type_id(TypeKey::Int { signed: true });
                instruction(&mut self.globals, op::TYPE_VECTOR, &[id, int, 2]);
            }
            TypeKey::Function { result, parameters } => {
                let mut operands = vec![id, *result];
                operands.extend(parameters);
                instruction(&mut self.globals, op::TYPE_FUNCTION, &operands);
            }
            TypeKey::Struct(_)
            | TypeKey::ExternalStruct(_)
            | TypeKey::Enum(_)
            | TypeKey::PushBlock(_) => {
                unreachable!("структуры объявляет `struct_type`")
            }
        }
        self.types.insert(key, id);
        id
    }

    fn bool_type(&mut self) -> u32 {
        self.type_id(TypeKey::Bool)
    }

    fn uint_type(&mut self) -> u32 {
        self.type_id(TypeKey::Int { signed: false })
    }

    /// Тип SPIR-V для типа IR. `index` на видеокарте — `uint32` (массивы — до 2³² элементов).
    fn ir_type(&mut self, value_type: &IrType) -> Result<u32> {
        Ok(match value_type {
            IrType::Unit => self.type_id(TypeKey::Void),
            IrType::Boolean => self.bool_type(),
            IrType::Integer(integer) if *integer == INDEX => self.uint_type(),
            IrType::Integer(integer) if integer.bits == 32 => self.type_id(TypeKey::Int {
                signed: integer.is_signed,
            }),
            IrType::Float32 => self.type_id(TypeKey::Float),
            IrType::Vector(lanes) => self.type_id(TypeKey::Vector(*lanes)),
            IrType::Struct(id) => self.struct_type(*id)?,
            IrType::Enum(id) => self.enum_type(*id)?,
            other => return Err(format!("the GPU has no `{other:?}` values")),
        })
    }

    /// Структура IR внутри кода видеокарты: без раскладки (её нельзя давать типам
    /// переменных функции).
    fn struct_type(&mut self, id: StructId) -> Result<u32> {
        if let Some(&type_id) = self.types.get(&TypeKey::Struct(id)) {
            return Ok(type_id);
        }
        let fields = self.module.structs[id.0].fields.clone();
        let mut members = Vec::new();
        for (_, field_type) in &fields {
            members.push(self.ir_type(field_type)?);
        }
        let type_id = self.new_id();
        let mut operands = vec![type_id];
        operands.extend(&members);
        instruction(&mut self.globals, op::TYPE_STRUCT, &operands);
        self.name(type_id, &self.module.structs[id.0].name.clone());
        self.types.insert(TypeKey::Struct(id), type_id);
        Ok(type_id)
    }

    /// Тип значения в памяти, общей с процессором: структуры — со смещениями полей
    /// процессора, остальное — как внутри.
    fn external_type(&mut self, value_type: &IrType) -> Result<u32> {
        let IrType::Struct(id) = value_type else {
            return self.ir_type(value_type);
        };
        if let Some(&type_id) = self.types.get(&TypeKey::ExternalStruct(*id)) {
            return Ok(type_id);
        }
        let fields = self.module.structs[id.0].fields.clone();
        let mut members = Vec::new();
        for (_, field_type) in &fields {
            members.push(self.external_type(field_type)?);
        }
        let type_id = self.new_id();
        let mut operands = vec![type_id];
        operands.extend(&members);
        instruction(&mut self.globals, op::TYPE_STRUCT, &operands);
        let offsets = self.layout.structs[id.0].field_offsets.clone();
        for (member, offset) in offsets.iter().enumerate() {
            instruction(
                &mut self.annotations,
                op::MEMBER_DECORATE,
                &[type_id, member as u32, decoration::OFFSET, *offset as u32],
            );
        }
        self.name(
            type_id,
            &format!("{}.memory", self.module.structs[id.0].name),
        );
        self.types.insert(TypeKey::ExternalStruct(*id), type_id);
        Ok(type_id)
    }

    /// Значение из общей памяти → значение кода видеокарты (структуры — по полям).
    fn internal_layout_of(
        &mut self,
        state: &mut FunctionState,
        value: u32,
        value_type: &IrType,
    ) -> Result<u32> {
        self.convert_layout(state, value, value_type, true)
    }

    fn external_layout_of(
        &mut self,
        state: &mut FunctionState,
        value: u32,
        value_type: &IrType,
    ) -> Result<u32> {
        self.convert_layout(state, value, value_type, false)
    }

    fn convert_layout(
        &mut self,
        state: &mut FunctionState,
        value: u32,
        value_type: &IrType,
        to_internal: bool,
    ) -> Result<u32> {
        let IrType::Struct(id) = value_type else {
            return Ok(value);
        };
        let fields = self.module.structs[id.0].fields.clone();
        let mut parts = Vec::new();
        for (index, (_, field_type)) in fields.iter().enumerate() {
            let source_type = if to_internal {
                self.external_type(field_type)?
            } else {
                self.ir_type(field_type)?
            };
            let part = self.emit(
                state,
                op::COMPOSITE_EXTRACT,
                source_type,
                &[value, index as u32],
            );
            parts.push(self.convert_layout(state, part, field_type, to_internal)?);
        }
        let target = if to_internal {
            self.ir_type(value_type)?
        } else {
            self.external_type(value_type)?
        };
        Ok(self.emit(state, op::COMPOSITE_CONSTRUCT, target, &parts))
    }

    /// Тип, на который указывает указатель этого класса памяти.
    fn pointee_type(&mut self, class: u32, value_type: &IrType) -> Result<u32> {
        if matches!(class, storage::STORAGE_BUFFER | storage::PUSH_CONSTANT) {
            self.external_type(value_type)
        } else {
            self.ir_type(value_type)
        }
    }

    /// Перечисление: `{ номер, данные варианта 0..., данные варианта 1..., ... }`.
    fn enum_type(&mut self, id: EnumId) -> Result<u32> {
        if let Some(&type_id) = self.types.get(&TypeKey::Enum(id)) {
            return Ok(type_id);
        }
        let mut members = vec![self.uint_type()];
        for variant in self.module.enums[id.0].variants.clone() {
            for field in &variant.payload {
                members.push(self.ir_type(field)?);
            }
        }
        let type_id = self.new_id();
        let mut operands = vec![type_id];
        operands.extend(&members);
        instruction(&mut self.globals, op::TYPE_STRUCT, &operands);
        self.name(type_id, &self.module.enums[id.0].name.clone());
        self.types.insert(TypeKey::Enum(id), type_id);
        Ok(type_id)
    }

    /// Место данных варианта в структуре перечисления.
    fn variant_member(&self, id: EnumId, variant: usize, field: usize) -> u32 {
        let before: usize = self.module.enums[id.0].variants[..variant]
            .iter()
            .map(|variant| variant.payload.len())
            .sum();
        (1 + before + field) as u32
    }

    fn pointer_type(&mut self, class: u32, pointee: u32) -> u32 {
        self.type_id(TypeKey::Pointer { class, pointee })
    }

    fn constant_bits(&mut self, type_id: u32, bits: u32) -> u32 {
        if let Some(&id) = self.constants.get(&(type_id, bits)) {
            return id;
        }
        let id = self.new_id();
        instruction(&mut self.globals, op::CONSTANT, &[type_id, id, bits]);
        self.constants.insert((type_id, bits), id);
        id
    }

    fn uint_constant(&mut self, value: u32) -> u32 {
        let uint = self.uint_type();
        self.constant_bits(uint, value)
    }

    fn bool_constant(&mut self, value: bool) -> u32 {
        let bool_type = self.bool_type();
        let key = (bool_type, u32::from(value));
        if let Some(&id) = self.constants.get(&key) {
            return id;
        }
        let id = self.new_id();
        let opcode = if value {
            op::CONSTANT_TRUE
        } else {
            op::CONSTANT_FALSE
        };
        instruction(&mut self.globals, opcode, &[bool_type, id]);
        self.constants.insert(key, id);
        id
    }

    fn null(&mut self, type_id: u32) -> u32 {
        if let Some(&id) = self.null_constants.get(&type_id) {
            return id;
        }
        let id = self.new_id();
        instruction(&mut self.globals, op::CONSTANT_NULL, &[type_id, id]);
        self.null_constants.insert(type_id, id);
        id
    }

    fn undefined(&mut self, type_id: u32) -> u32 {
        if let Some(&id) = self.undefined.get(&type_id) {
            return id;
        }
        let id = self.new_id();
        instruction(&mut self.globals, op::UNDEF, &[type_id, id]);
        self.undefined.insert(type_id, id);
        id
    }

    fn name(&mut self, id: u32, name: &str) {
        let mut operands = vec![id];
        operands.extend(string_words(name));
        instruction(&mut self.names, op::NAME, &operands);
    }

    fn decorate(&mut self, id: u32, operands: &[u32]) {
        let mut words = vec![id];
        words.extend_from_slice(operands);
        instruction(&mut self.annotations, op::DECORATE, &words);
    }

    /// Переменные потока для ловушек и буфер ловушек (набор 1, привязка 0).
    fn declare_trap_state(&mut self) {
        let bool_type = self.bool_type();
        let uint = self.uint_type();
        let bool_pointer = self.pointer_type(storage::PRIVATE, bool_type);
        let uint_pointer = self.pointer_type(storage::PRIVATE, uint);
        self.trapped = self.new_id();
        instruction(
            &mut self.globals,
            op::VARIABLE,
            &[bool_pointer, self.trapped, storage::PRIVATE],
        );
        self.name(self.trapped, "trapped");
        self.thread_index = self.new_id();
        instruction(
            &mut self.globals,
            op::VARIABLE,
            &[uint_pointer, self.thread_index, storage::PRIVATE],
        );
        self.name(self.thread_index, "threadIndex");
        let block = self.type_id(TypeKey::TrapBlock);
        let block_pointer = self.pointer_type(storage::STORAGE_BUFFER, block);
        self.trap_buffer = self.new_id();
        instruction(
            &mut self.globals,
            op::VARIABLE,
            &[block_pointer, self.trap_buffer, storage::STORAGE_BUFFER],
        );
        self.name(self.trap_buffer, "traps");
        self.decorate(self.trap_buffer, &[decoration::DESCRIPTOR_SET, 1]);
        self.decorate(self.trap_buffer, &[decoration::BINDING, 0]);
    }

    // ----- Точки входа -----

    fn emit_kernel(
        &mut self,
        kernel_index: usize,
        kernel: FunctionId,
        group_size: [u32; 3],
    ) -> Result<KernelInterface> {
        let module = self.module;
        let function = &module.functions[kernel.0];
        let name = function.name.clone();
        let parameter_types: Vec<IrType> = function
            .parameters
            .iter()
            .map(|parameter| function.value_type(*parameter).clone())
            .collect();
        // Параметры после `GpuThread`: массивы (структура `GpuArray` или указатель на неё)
        // и значения.
        let mut arrays = Vec::new();
        let mut textures = Vec::new();
        let mut buffers = Vec::new();
        let mut values: Vec<(usize, IrType)> = Vec::new();
        let mut kinds: Vec<ParameterKind> = Vec::new();
        // Привязки набора 0 — массивы и текстуры по порядку параметров.
        let mut next_binding = 0u32;
        let mut srgb_bits = 0u32;
        for (position, parameter_type) in parameter_types.iter().enumerate().skip(1) {
            let (pointee, is_pointer) = match parameter_type {
                IrType::Pointer(pointee) => (&**pointee, true),
                other => (other, false),
            };
            if self.is_texture(pointee) {
                let is_float = self.is_float_texture(pointee);
                let texture = self.texture_variable(is_pointer, is_float, next_binding, &name);
                if is_pointer && !is_float {
                    self.textures[texture].srgb_bit = Some(srgb_bits);
                    srgb_bits += 1;
                }
                kinds.push(ParameterKind::Texture(texture, is_pointer));
                textures.push(TextureBinding {
                    binding: next_binding,
                    is_written: is_pointer,
                    is_float,
                    sampling: Sampling::default(),
                });
                next_binding += 1;
                continue;
            }
            if let Some(element) = self.gpu_array_element(pointee) {
                let is_atomic = matches!(pointee, IrType::Struct(id)
                    if module.structs[id.0].name == "GpuArrayAtomic");
                let is_written = is_pointer || is_atomic;
                let binding = next_binding;
                next_binding += 1;
                let (variable, stride) =
                    self.buffer_variable(&element, binding, is_written, &name)?;
                kinds.push(ParameterKind::Buffer(buffers.len(), is_pointer));
                buffers.push(Buffer {
                    variable,
                    element: element.clone(),
                });
                arrays.push(ArrayBinding {
                    binding,
                    element,
                    stride,
                    is_written,
                    is_atomic,
                });
            } else {
                if matches!(parameter_type, IrType::Pointer(_)) {
                    return Err(format!(
                        "kernel `{name}`: only arrays and textures can be `exclusive`"
                    ));
                }
                kinds.push(ParameterKind::Value);
                values.push((position, parameter_type.clone()));
            }
        }
        // Константы запуска: три числа потоков, затем значения (`boolean` — как `uint32`).
        let uint = self.uint_type();
        let mut members = vec![uint, uint, uint];
        let mut offsets = vec![0u32, 4, 8];
        let mut end = 12u64;
        let mut value_offsets = Vec::new();
        for (_, value_type) in &values {
            let stored = if *value_type == IrType::Boolean {
                IrType::Integer(IntegerType::TAG)
            } else {
                value_type.clone()
            };
            self.require_buffer_type(&stored, &name)?;
            let layout = self.layout.layout_of(&stored);
            let offset = end.div_ceil(layout.alignment.max(1)) * layout.alignment.max(1);
            members.push(self.external_type(&stored)?);
            offsets.push(offset as u32);
            value_offsets.push(offset as u32);
            end = offset + layout.size;
        }
        // Слово sRGB записываемых текстур — после значений.
        let srgb_mask_offset = (srgb_bits > 0).then(|| {
            let offset = end.div_ceil(4) * 4;
            members.push(uint);
            offsets.push(offset as u32);
            end = offset + 4;
            offset as u32
        });
        let push_block = self.new_id();
        let mut operands = vec![push_block];
        operands.extend(&members);
        instruction(&mut self.globals, op::TYPE_STRUCT, &operands);
        self.types
            .insert(TypeKey::PushBlock(kernel_index), push_block);
        self.decorate(push_block, &[decoration::BLOCK]);
        for (member, offset) in offsets.iter().enumerate() {
            instruction(
                &mut self.annotations,
                op::MEMBER_DECORATE,
                &[push_block, member as u32, decoration::OFFSET, *offset],
            );
        }
        let push_pointer = self.pointer_type(storage::PUSH_CONSTANT, push_block);
        let push_variable = self.new_id();
        instruction(
            &mut self.globals,
            op::VARIABLE,
            &[push_pointer, push_variable, storage::PUSH_CONSTANT],
        );
        self.name(push_variable, &format!("{name}.launch"));

        // Встроенные номера потока.
        let uvec3 = self.uvec3_type();
        let mut built_ins = Vec::new();
        for (built_in, value_type) in [
            (built_in::GLOBAL_INVOCATION_ID, uvec3),
            (built_in::LOCAL_INVOCATION_INDEX, uint),
            (built_in::WORKGROUP_ID, uvec3),
            (built_in::NUM_WORKGROUPS, uvec3),
        ] {
            let pointer = self.pointer_type(storage::INPUT, value_type);
            let variable = self.new_id();
            instruction(
                &mut self.globals,
                op::VARIABLE,
                &[pointer, variable, storage::INPUT],
            );
            self.decorate(variable, &[decoration::BUILT_IN, built_in]);
            built_ins.push((variable, value_type));
        }

        // Функция точки входа: пролог (номер потока, константы) и тело ядра.
        let void = self.type_id(TypeKey::Void);
        let function_type = self.type_id(TypeKey::Function {
            result: void,
            parameters: Vec::new(),
        });
        let entry = self.new_id();
        self.name(entry, &name);
        let mut operands = vec![5, entry];
        operands.extend(string_words(&name));
        operands.extend(built_ins.iter().map(|(variable, _)| *variable));
        instruction(&mut self.entry_points, op::ENTRY_POINT, &operands);
        instruction(
            &mut self.execution_modes,
            op::EXECUTION_MODE,
            &[entry, 17, group_size[0], group_size[1], group_size[2]],
        );
        self.preserve_float_rules(entry);

        // Ядро с обменом: общая память группы на каждый обмен и «жив ли поток».
        let group_kernel = self.groups.get(&kernel).cloned();
        let tile_base = self.tiles.len();
        let mut group_memory = 0u64;
        if let Some(group) = &group_kernel {
            let threads: u32 = group_size.iter().product();
            for (number, element) in group.tiles.iter().enumerate() {
                let element_type = self.ir_type(element)?;
                let array = self.type_id(TypeKey::FixedArray {
                    element: element_type,
                    length: threads,
                });
                let pointer = self.pointer_type(storage::WORKGROUP, array);
                let variable = self.new_id();
                instruction(
                    &mut self.globals,
                    op::VARIABLE,
                    &[pointer, variable, storage::WORKGROUP],
                );
                self.name(variable, &format!("{name}.shared{number}"));
                group_memory += u64::from(threads) * self.layout.layout_of(element).size;
                self.tiles.push(GroupTileVariable {
                    variable,
                    element: element.clone(),
                    count: threads,
                });
            }
            // Столько общей памяти группы есть у любой видеокарты с Vulkan.
            if group_memory > 16384 {
                return Err(format!(
                    "kernel `{name}` shares {group_memory} bytes with its group; every Vulkan GPU has 16384"
                ));
            }
            if self.active == 0 {
                let bool_type = self.bool_type();
                let pointer = self.pointer_type(storage::PRIVATE, bool_type);
                self.active = self.new_id();
                instruction(
                    &mut self.globals,
                    op::VARIABLE,
                    &[pointer, self.active, storage::PRIVATE],
                );
                self.name(self.active, "threadIsActive");
            }
        }
        let mut state = self.function_state(function, buffers, None)?;
        // Пролог — свой блок перед телом.
        let prologue_label = self.new_id();
        state.label = prologue_label;
        let false_value = self.bool_constant(false);
        instruction(&mut state.words, op::STORE, &[self.trapped, false_value]);
        let global = self.load_built_in(&mut state, built_ins[0]);
        let local_index = self.load_built_in(&mut state, built_ins[1]);
        let group = self.load_built_in(&mut state, built_ins[2]);
        let group_count = self.load_built_in(&mut state, built_ins[3]);
        let mut counts = Vec::new();
        for member in 0..3 {
            let member_id = self.uint_constant(member);
            let pointer_type = self.pointer_type(storage::PUSH_CONSTANT, uint);
            let pointer = self.new_id();
            instruction(
                &mut state.words,
                op::ACCESS_CHAIN,
                &[pointer_type, pointer, push_variable, member_id],
            );
            counts.push(self.emit(&mut state, op::LOAD, uint, &[pointer]));
        }
        let mut position = Vec::new();
        for axis in 0..3 {
            position.push(self.emit(&mut state, op::COMPOSITE_EXTRACT, uint, &[global, axis]));
        }
        // Потоки за пределами сетки (последняя группа неполная) сразу выходят.
        let bool_type = self.bool_type();
        let mut outside: Option<u32> = None;
        for axis in 0..3 {
            let beyond = self.emit(
                &mut state,
                op::U_GREATER_THAN_EQUAL,
                bool_type,
                &[position[axis], counts[axis]],
            );
            outside = Some(match outside {
                None => beyond,
                Some(previous) => {
                    self.emit(&mut state, op::LOGICAL_OR, bool_type, &[previous, beyond])
                }
            });
        }
        let outside = outside.unwrap_or(false_value);
        if group_kernel.is_some() {
            // Ядро с обменом: лишние потоки не уходят — группа ждёт всех у барьеров; они
            // только не выполняют отрезков.
            let inside = self.emit(&mut state, op::LOGICAL_NOT, bool_type, &[outside]);
            instruction(&mut state.words, op::STORE, &[self.active, inside]);
            state.group = Some(GroupEmission {
                tile_base,
                local_index,
            });
        } else {
            let leave = self.new_id();
            let inside = self.new_id();
            instruction(&mut state.words, op::SELECTION_MERGE, &[inside, 0]);
            instruction(
                &mut state.words,
                op::BRANCH_CONDITIONAL,
                &[outside, leave, inside],
            );
            self.start_label(&mut state, leave);
            instruction(&mut state.words, op::RETURN, &[]);
            self.start_label(&mut state, inside);
        }
        // index = x + y·ширина + z·ширина·высота (в пределах сетки переполнения нет).
        let row = self.emit(&mut state, op::I_MUL, uint, &[position[1], counts[0]]);
        let plane = self.emit(&mut state, op::I_MUL, uint, &[counts[0], counts[1]]);
        let depth = self.emit(&mut state, op::I_MUL, uint, &[position[2], plane]);
        let partial = self.emit(&mut state, op::I_ADD, uint, &[position[0], row]);
        let index = self.emit(&mut state, op::I_ADD, uint, &[partial, depth]);
        instruction(&mut state.words, op::STORE, &[self.thread_index, index]);
        let mut group_parts = Vec::new();
        let mut group_sizes = Vec::new();
        for axis in 0..3 {
            group_parts.push(self.emit(&mut state, op::COMPOSITE_EXTRACT, uint, &[group, axis]));
            group_sizes.push(self.emit(
                &mut state,
                op::COMPOSITE_EXTRACT,
                uint,
                &[group_count, axis],
            ));
        }
        let group_row = self.emit(
            &mut state,
            op::I_MUL,
            uint,
            &[group_parts[1], group_sizes[0]],
        );
        let group_plane = self.emit(
            &mut state,
            op::I_MUL,
            uint,
            &[group_sizes[0], group_sizes[1]],
        );
        let group_depth = self.emit(&mut state, op::I_MUL, uint, &[group_parts[2], group_plane]);
        let group_partial = self.emit(&mut state, op::I_ADD, uint, &[group_parts[0], group_row]);
        let group_index = self.emit(&mut state, op::I_ADD, uint, &[group_partial, group_depth]);
        let thread_type = self.ir_type(&parameter_types[0])?;
        let thread = self.emit(
            &mut state,
            op::COMPOSITE_CONSTRUCT,
            thread_type,
            &[
                index,
                position[0],
                position[1],
                position[2],
                local_index,
                group_index,
            ],
        );
        state
            .values
            .insert(function.parameters[0], Value::Id(thread));
        for (position, kind) in kinds.iter().enumerate() {
            let parameter = function.parameters[position + 1];
            let value = match *kind {
                ParameterKind::Buffer(buffer, true) => Value::BufferPointer(buffer),
                ParameterKind::Buffer(buffer, false) => Value::Buffer(buffer),
                ParameterKind::Texture(texture, true) => Value::TexturePointer(texture),
                ParameterKind::Texture(texture, false) => Value::Texture(texture),
                ParameterKind::Value => continue,
            };
            state.values.insert(parameter, value);
        }
        for (member, (position, value_type)) in values.iter().enumerate() {
            let parameter = function.parameters[*position];
            let stored = if *value_type == IrType::Boolean {
                IrType::Integer(IntegerType::TAG)
            } else {
                value_type.clone()
            };
            let stored_type = self.external_type(&stored)?;
            let pointer_type = self.pointer_type(storage::PUSH_CONSTANT, stored_type);
            let member_id = self.uint_constant(3 + member as u32);
            let pointer = self.new_id();
            instruction(
                &mut state.words,
                op::ACCESS_CHAIN,
                &[pointer_type, pointer, push_variable, member_id],
            );
            let loaded = self.emit(&mut state, op::LOAD, stored_type, &[pointer]);
            let mut loaded = self.internal_layout_of(&mut state, loaded, &stored)?;
            if *value_type == IrType::Boolean {
                let zero = self.uint_constant(0);
                loaded = self.emit(&mut state, op::I_NOT_EQUAL, bool_type, &[loaded, zero]);
            }
            state.values.insert(parameter, Value::Id(loaded));
        }
        if srgb_mask_offset.is_some() {
            if self.srgb_mask == 0 {
                let pointer = self.pointer_type(storage::PRIVATE, uint);
                self.srgb_mask = self.new_id();
                instruction(
                    &mut self.globals,
                    op::VARIABLE,
                    &[pointer, self.srgb_mask, storage::PRIVATE],
                );
                self.name(self.srgb_mask, "srgbTextures");
            }
            let pointer_type = self.pointer_type(storage::PUSH_CONSTANT, uint);
            let member_id = self.uint_constant(3 + values.len() as u32);
            let pointer = self.new_id();
            instruction(
                &mut state.words,
                op::ACCESS_CHAIN,
                &[pointer_type, pointer, push_variable, member_id],
            );
            let mask = self.emit(&mut state, op::LOAD, uint, &[pointer]);
            instruction(&mut state.words, op::STORE, &[self.srgb_mask, mask]);
        }
        // Из пролога — в первый блок тела.
        let body_label = state.labels[0];
        instruction(&mut state.words, op::BRANCH, &[body_label]);
        let prologue = std::mem::take(&mut state.words);
        let prologue_tail = state.label;
        self.emit_blocks(&mut state)?;
        self.finish_function(
            &mut state,
            entry,
            void,
            function_type,
            &[],
            Some((prologue_label, prologue, prologue_tail)),
        );
        Ok(KernelInterface {
            name,
            group_size,
            arrays,
            textures,
            push_constant_size: (end.div_ceil(4) * 4) as u32,
            value_offsets,
            group_memory: group_memory as u32,
            srgb_mask_offset,
        })
    }

    /// Блок констант запуска из значений (`boolean` — как `uint32`) после слов `prefix`
    /// (их смещения). Ответ: переменная блока (если он пуст — `None`), смещения значений,
    /// конец блока.
    fn push_block(
        &mut self,
        block_index: usize,
        prefix: &[u32],
        start: u64,
        values: &[IrType],
        name: &str,
    ) -> Result<(Option<u32>, Vec<u32>, u64)> {
        let uint = self.uint_type();
        let mut members: Vec<u32> = prefix.iter().map(|_| uint).collect();
        let mut offsets: Vec<u32> = prefix.to_vec();
        let mut end = prefix.last().map_or(start, |last| u64::from(*last) + 4);
        let mut value_offsets = Vec::new();
        for value_type in values {
            let stored = if *value_type == IrType::Boolean {
                IrType::Integer(IntegerType::TAG)
            } else {
                value_type.clone()
            };
            self.require_buffer_type(&stored, name)?;
            let layout = self.layout.layout_of(&stored);
            let offset = end.div_ceil(layout.alignment.max(1)) * layout.alignment.max(1);
            members.push(self.external_type(&stored)?);
            offsets.push(offset as u32);
            value_offsets.push(offset as u32);
            end = offset + layout.size;
        }
        if members.is_empty() {
            return Ok((None, value_offsets, end));
        }
        let block = self.new_id();
        let mut operands = vec![block];
        operands.extend(&members);
        instruction(&mut self.globals, op::TYPE_STRUCT, &operands);
        self.types.insert(TypeKey::PushBlock(block_index), block);
        self.decorate(block, &[decoration::BLOCK]);
        for (member, offset) in offsets.iter().enumerate() {
            instruction(
                &mut self.annotations,
                op::MEMBER_DECORATE,
                &[block, member as u32, decoration::OFFSET, *offset],
            );
        }
        let pointer = self.pointer_type(storage::PUSH_CONSTANT, block);
        let variable = self.new_id();
        instruction(
            &mut self.globals,
            op::VARIABLE,
            &[pointer, variable, storage::PUSH_CONSTANT],
        );
        self.name(variable, &format!("{name}.constants"));
        Ok((Some(variable), value_offsets, end))
    }

    /// Значение номер `member` блока констант — как значение кода видеокарты.
    fn load_push_value(
        &mut self,
        state: &mut FunctionState,
        variable: u32,
        member: u32,
        value_type: &IrType,
    ) -> Result<u32> {
        let stored = if *value_type == IrType::Boolean {
            IrType::Integer(IntegerType::TAG)
        } else {
            value_type.clone()
        };
        let stored_type = self.external_type(&stored)?;
        let pointer_type = self.pointer_type(storage::PUSH_CONSTANT, stored_type);
        let member_id = self.uint_constant(member);
        let pointer = self.new_id();
        instruction(
            &mut state.words,
            op::ACCESS_CHAIN,
            &[pointer_type, pointer, variable, member_id],
        );
        let loaded = self.emit(state, op::LOAD, stored_type, &[pointer]);
        let mut loaded = self.internal_layout_of(state, loaded, &stored)?;
        if *value_type == IrType::Boolean {
            let zero = self.uint_constant(0);
            let bool_type = self.bool_type();
            loaded = self.emit(state, op::I_NOT_EQUAL, bool_type, &[loaded, zero]);
        }
        Ok(loaded)
    }

    /// Переменная входа или выхода шейдера: место или встроенное значение.
    fn interface_variable(
        &mut self,
        class: u32,
        value_type: &IrType,
        location: Option<u32>,
        built_in: u32,
        flat: bool,
    ) -> Result<u32> {
        let type_id = self.ir_type(value_type)?;
        let pointer = self.pointer_type(class, type_id);
        let variable = self.new_id();
        instruction(&mut self.globals, op::VARIABLE, &[pointer, variable, class]);
        match location {
            Some(location) => self.decorate(variable, &[decoration::LOCATION, location]),
            None => self.decorate(variable, &[decoration::BUILT_IN, built_in]),
        }
        // Целые между стадиями не смешиваются по треугольнику: `Flat`.
        if flat && matches!(value_type, IrType::Integer(_)) {
            self.decorate(variable, &[decoration::FLAT]);
        }
        Ok(variable)
    }

    /// Точка входа шейдера: входы — поля первого параметра, выходы — поля результата (у
    /// пиксельного — цвет в месте 0); остальные параметры — константы рисунка. Сам шейдер —
    /// обычная функция SPIR-V, точка входа её вызывает.
    fn emit_shader(
        &mut self,
        block_index: usize,
        shader: FunctionId,
        stage: ShaderStage,
        instanced: bool,
    ) -> Result<ShaderInterface> {
        let module = self.module;
        let function = &module.functions[shader.0];
        let name = function.name.clone();
        let callee = self.function_id(shader);
        let parameter_types: Vec<IrType> = function
            .parameters
            .iter()
            .map(|parameter| function.value_type(*parameter).clone())
            .collect();
        let Some(IrType::Struct(input_struct)) = parameter_types.first().cloned() else {
            return Err(format!(
                "shader `{name}`: the first parameter is not a struct"
            ));
        };
        // Текстуры и массивы — переменные набора 0 (функция шейдера видит их сразу, их не
        // передают); остальное — константы рисунка. Привязки — по порядку параметров, у
        // вершинного шейдера — со своего начала.
        let mut values: Vec<IrType> = Vec::new();
        let mut textures = Vec::new();
        let mut arrays = Vec::new();
        let mut buffers = Vec::new();
        let mut bindings: Vec<Option<Value>> = vec![None];
        let first_binding = match stage {
            ShaderStage::Vertex => crate::VERTEX_TEXTURE_FIRST_BINDING,
            ShaderStage::Fragment => 0,
        };
        // У пиксельного шейдера флаг значит другое: в конце — два скрытых параметра,
        // скорости изменения входа (`lowering`: `FragmentGradients`).
        let gradients = stage == ShaderStage::Fragment && instanced;
        let instanced = instanced && stage == ShaderStage::Vertex;
        let declared = parameter_types.len() - if gradients { 2 } else { 0 };
        // Данные копии — второй параметр вершинного шейдера `vertex(instance: …)`: входы.
        let instance_struct = match (instanced, parameter_types.get(1)) {
            (false, _) => None,
            (true, Some(IrType::Struct(id))) => Some(*id),
            (true, _) => {
                return Err(format!(
                    "shader `{name}`: the data of a copy is not a struct"
                ));
            }
        };
        for (position, parameter_type) in parameter_types.iter().enumerate().take(declared).skip(1)
        {
            if position == 1 && instance_struct.is_some() {
                bindings.push(None);
                continue;
            }
            if matches!(parameter_type, IrType::Pointer(_)) {
                return Err(format!(
                    "shader `{name}`: a shader only reads its parameters"
                ));
            }
            let is_texture = self.is_texture(parameter_type);
            let array_element = self.gpu_array_element(parameter_type);
            if (is_texture || array_element.is_some())
                && textures.len() + arrays.len() == crate::SHADER_RESOURCE_LIMIT
            {
                return Err(format!(
                    "shader `{name}`: more than {} textures and arrays",
                    crate::SHADER_RESOURCE_LIMIT
                ));
            }
            let binding = first_binding + (textures.len() + arrays.len()) as u32;
            if let Some(element) = array_element {
                let (variable, stride) = self.buffer_variable(&element, binding, false, &name)?;
                bindings.push(Some(Value::Buffer(buffers.len())));
                buffers.push(Buffer {
                    variable,
                    element: element.clone(),
                });
                arrays.push(ArrayBinding {
                    binding,
                    element,
                    stride,
                    is_written: false,
                    is_atomic: false,
                });
            } else if is_texture {
                let is_float = self.is_float_texture(parameter_type);
                let texture = self.texture_variable(false, is_float, binding, &name);
                textures.push(TextureBinding {
                    binding,
                    is_written: false,
                    is_float,
                    sampling: Sampling::default(),
                });
                bindings.push(Some(Value::Texture(texture)));
            } else {
                values.push(parameter_type.clone());
                bindings.push(None);
            }
        }
        if gradients {
            bindings.extend([None, None]);
        }
        if !textures.is_empty() || !arrays.is_empty() {
            self.segment_bindings.insert(shader, (bindings, buffers));
        }
        // Константы рисунка: вершинного шейдера — с байта 0, пиксельного — сразу за самым
        // большим блоком вершинных (оба живут в одном конвейере). Vulkan гарантирует 128
        // байтов на обоих вместе, видеокарты ПК дают 256; сколько у этой — проверяет
        // среда выполнения.
        let start = match stage {
            ShaderStage::Vertex => 0,
            ShaderStage::Fragment => self.fragment_push_start,
        };
        let (push_variable, value_offsets, end) =
            self.push_block(block_index, &[], start, &values, &name)?;
        if end > SHADER_PUSH_LIMIT {
            return Err(format!(
                "`{name}`: the values of the shaders take {end} bytes, more than {SHADER_PUSH_LIMIT} \
                 (pass large data in a `GpuArray`)"
            ));
        }

        let is_vertex = stage == ShaderStage::Vertex;
        let mut interface = Vec::new();
        let mut inputs = Vec::new();
        let mut input_variables = Vec::new();
        let mut next_location = 0;
        let input_offsets = self.layout.structs[input_struct.0].field_offsets.clone();
        let input_stride = self.layout.layout_of(&IrType::Struct(input_struct)).size as u32;
        for (field_number, (field, field_type)) in module.structs[input_struct.0]
            .fields
            .clone()
            .into_iter()
            .enumerate()
        {
            let is_position = !is_vertex && field == "position";
            let location = if is_position {
                None
            } else {
                next_location += 1;
                Some(next_location - 1)
            };
            let variable = self.interface_variable(
                storage::INPUT,
                &field_type,
                location,
                built_in::FRAG_COORD,
                !is_vertex,
            )?;
            interface.push(variable);
            input_variables.push((variable, field_type.clone()));
            inputs.push(ShaderSlot {
                location,
                field,
                value_type: field_type,
                offset: input_offsets.get(field_number).copied().unwrap_or(0) as u32,
            });
        }
        // Входы копии: места — после входов вершины, видеокарта меняет их раз на копию.
        let mut instance_inputs = Vec::new();
        let mut instance_variables = Vec::new();
        let mut instance_stride = 0;
        if let Some(instance_struct) = instance_struct {
            let offsets = self.layout.structs[instance_struct.0].field_offsets.clone();
            instance_stride = self.layout.layout_of(&IrType::Struct(instance_struct)).size as u32;
            for (field_number, (field, field_type)) in module.structs[instance_struct.0]
                .fields
                .clone()
                .into_iter()
                .enumerate()
            {
                let location = Some(next_location);
                next_location += 1;
                let variable =
                    self.interface_variable(storage::INPUT, &field_type, location, 0, false)?;
                interface.push(variable);
                instance_variables.push((variable, field_type.clone()));
                instance_inputs.push(ShaderSlot {
                    location,
                    field,
                    value_type: field_type,
                    offset: offsets.get(field_number).copied().unwrap_or(0) as u32,
                });
            }
        }
        let mut outputs = Vec::new();
        let mut output_variables = Vec::new();
        match (&function.return_type, stage) {
            (IrType::Struct(output_struct), ShaderStage::Vertex) => {
                let mut next_location = 0;
                for (field, field_type) in module.structs[output_struct.0].fields.clone() {
                    let location = if field == "position" {
                        None
                    } else {
                        next_location += 1;
                        Some(next_location - 1)
                    };
                    let variable = self.interface_variable(
                        storage::OUTPUT,
                        &field_type,
                        location,
                        built_in::POSITION,
                        true,
                    )?;
                    interface.push(variable);
                    output_variables.push((variable, field_type.clone()));
                    outputs.push(ShaderSlot {
                        location,
                        field,
                        value_type: field_type,
                        offset: 0,
                    });
                }
            }
            (IrType::Vector(4), ShaderStage::Fragment) => {
                let color = IrType::Vector(4);
                let variable =
                    self.interface_variable(storage::OUTPUT, &color, Some(0), 0, false)?;
                interface.push(variable);
                output_variables.push((variable, color.clone()));
                outputs.push(ShaderSlot {
                    location: Some(0),
                    field: "color".to_string(),
                    value_type: color,
                    offset: 0,
                });
            }
            _ => {
                return Err(format!(
                    "shader `{name}` returns something a {stage:?} shader cannot"
                ));
            }
        }

        let void = self.type_id(TypeKey::Void);
        let function_type = self.type_id(TypeKey::Function {
            result: void,
            parameters: Vec::new(),
        });
        let entry = self.new_id();
        self.name(entry, &format!("{name}.entry"));
        let model = if is_vertex { 0 } else { 4 };
        let mut operands = vec![model, entry];
        operands.extend(string_words(&name));
        operands.extend(&interface);
        instruction(&mut self.entry_points, op::ENTRY_POINT, &operands);
        self.preserve_float_rules(entry);
        if !is_vertex {
            // Начало координат пикселей — левый верхний угол (так требует Vulkan).
            instruction(&mut self.execution_modes, op::EXECUTION_MODE, &[entry, 7]);
        }

        let mut state = self.function_state(function, Vec::new(), None)?;
        state.label = self.new_id();
        let false_value = self.bool_constant(false);
        let zero = self.uint_constant(0);
        instruction(&mut state.words, op::STORE, &[self.trapped, false_value]);
        instruction(&mut state.words, op::STORE, &[self.thread_index, zero]);
        let mut parts = Vec::new();
        for (variable, field_type) in &input_variables {
            let type_id = self.ir_type(field_type)?;
            parts.push(self.emit(&mut state, op::LOAD, type_id, &[*variable]));
        }
        let input_type = self.ir_type(&IrType::Struct(input_struct))?;
        let input = self.emit(&mut state, op::COMPOSITE_CONSTRUCT, input_type, &parts);
        let mut arguments = vec![input];
        if let Some(instance_struct) = instance_struct {
            let mut parts = Vec::new();
            for (variable, field_type) in &instance_variables {
                let type_id = self.ir_type(field_type)?;
                parts.push(self.emit(&mut state, op::LOAD, type_id, &[*variable]));
            }
            let instance_type = self.ir_type(&IrType::Struct(instance_struct))?;
            arguments.push(self.emit(&mut state, op::COMPOSITE_CONSTRUCT, instance_type, &parts));
        }
        if let Some(variable) = push_variable {
            for (member, value_type) in values.iter().enumerate() {
                arguments.push(self.load_push_value(
                    &mut state,
                    variable,
                    member as u32,
                    value_type,
                )?);
            }
        }
        // Скорости изменения входа: дробные поля — разность с соседом пары квадрата 2×2
        // (`OpDPdxFine` / `OpDPdyFine`), целые — как есть (их не читают).
        if gradients {
            self.uses_derivatives = true;
            for derivative in [op::DPDX_FINE, op::DPDY_FINE] {
                let mut changes = Vec::new();
                for (part, (_, field_type)) in parts.iter().zip(&input_variables) {
                    let type_id = self.ir_type(field_type)?;
                    changes.push(match field_type {
                        IrType::Float32 | IrType::Vector(_) => {
                            self.emit(&mut state, derivative, type_id, &[*part])
                        }
                        _ => *part,
                    });
                }
                arguments.push(self.emit(
                    &mut state,
                    op::COMPOSITE_CONSTRUCT,
                    input_type,
                    &changes,
                ));
            }
        }
        let result_type = self.ir_type(&function.return_type)?;
        let mut call = vec![callee];
        call.extend(&arguments);
        let result = self.emit(&mut state, op::FUNCTION_CALL, result_type, &call);
        if is_vertex {
            for (index, (variable, field_type)) in output_variables.iter().enumerate() {
                let type_id = self.ir_type(field_type)?;
                let part = self.emit(
                    &mut state,
                    op::COMPOSITE_EXTRACT,
                    type_id,
                    &[result, index as u32],
                );
                instruction(&mut state.words, op::STORE, &[*variable, part]);
            }
        } else {
            instruction(
                &mut state.words,
                op::STORE,
                &[output_variables[0].0, result],
            );
        }
        instruction(&mut state.words, op::RETURN, &[]);
        instruction(
            &mut self.functions,
            op::FUNCTION,
            &[void, entry, 0, function_type],
        );
        instruction(&mut self.functions, op::LABEL, &[state.label]);
        self.functions.extend(std::mem::take(&mut state.words));
        instruction(&mut self.functions, op::FUNCTION_END, &[]);
        Ok(ShaderInterface {
            name,
            stage,
            inputs,
            outputs,
            textures,
            arrays,
            push_constant_size: (end.div_ceil(4) * 4) as u32,
            value_offsets,
            input_stride,
            instance_inputs,
            instance_stride,
        })
    }

    fn uvec3_type(&mut self) -> u32 {
        let uint = self.uint_type();
        if let Some(&id) = self.types.get(&TypeKey::Vector(103)) {
            return id;
        }
        let id = self.new_id();
        instruction(&mut self.globals, op::TYPE_VECTOR, &[id, uint, 3]);
        // Ключ вне диапазона векторов `float32`: это вектор `uint32`.
        self.types.insert(TypeKey::Vector(103), id);
        id
    }

    fn load_built_in(
        &mut self,
        state: &mut FunctionState,
        (variable, value_type): (u32, u32),
    ) -> u32 {
        self.emit(state, op::LOAD, value_type, &[variable])
    }

    /// Переменная массива видеокарты в привязке `binding` набора 0 (буфер хранения
    /// с массивом элементов без длины: её даёт привязка). Ответ — переменная и шаг.
    fn buffer_variable(
        &mut self,
        element: &IrType,
        binding: u32,
        is_written: bool,
        entry: &str,
    ) -> Result<(u32, u32)> {
        let stride = self.layout.layout_of(element).size as u32;
        self.require_buffer_type(element, entry)?;
        let element_id = self.external_type(element)?;
        let array = self.type_id(TypeKey::RuntimeArray {
            element: element_id,
            stride,
        });
        let block = self.type_id(TypeKey::BufferBlock { array });
        let pointer = self.pointer_type(storage::STORAGE_BUFFER, block);
        let variable = self.new_id();
        instruction(
            &mut self.globals,
            op::VARIABLE,
            &[pointer, variable, storage::STORAGE_BUFFER],
        );
        self.decorate(variable, &[decoration::DESCRIPTOR_SET, 0]);
        self.decorate(variable, &[decoration::BINDING, binding]);
        if !is_written {
            self.decorate(variable, &[decoration::NON_WRITABLE]);
        }
        self.name(variable, &format!("{entry}.array{binding}"));
        Ok((variable, stride))
    }

    /// Структура IR `GpuTexture` или `GpuTextureFloat` (`{ region, width, height, texels }`).
    fn is_texture(&self, value_type: &IrType) -> bool {
        matches!(value_type, IrType::Struct(id)
            if matches!(self.module.structs[id.0].name.as_str(), "GpuTexture" | "GpuTextureFloat"))
    }

    fn is_float_texture(&self, value_type: &IrType) -> bool {
        matches!(value_type, IrType::Struct(id) if self.module.structs[id.0].name == "GpuTextureFloat")
    }

    /// Переменная текстуры в привязке `binding` набора 0: картинка хранения (`exclusive`)
    /// или картинка со сэмплером. Ответ — номер в `textures`.
    fn texture_variable(&mut self, storage: bool, float: bool, binding: u32, entry: &str) -> usize {
        let image_type = self.type_id(TypeKey::Image {
            storage,
            float: float && storage,
        });
        let pointee = if storage {
            image_type
        } else {
            self.type_id(TypeKey::SampledImage)
        };
        let pointer = self.pointer_type(storage::UNIFORM_CONSTANT, pointee);
        let variable = self.new_id();
        instruction(
            &mut self.globals,
            op::VARIABLE,
            &[pointer, variable, storage::UNIFORM_CONSTANT],
        );
        self.decorate(variable, &[decoration::DESCRIPTOR_SET, 0]);
        self.decorate(variable, &[decoration::BINDING, binding]);
        self.name(variable, &format!("{entry}.texture{binding}"));
        self.textures.push(TextureVariable {
            variable,
            storage,
            float,
            entry: entry.to_string(),
            binding,
            sampling: None,
            srgb_bit: None,
        });
        self.textures.len() - 1
    }

    /// Вызов служебной функции текстуры (`texture_functions`) — команды картинок.
    fn emit_texture_call(
        &mut self,
        state: &mut FunctionState,
        function_name: &str,
        arguments: &[ValueId],
    ) -> Result<Value> {
        let name = state.function.name.clone();
        let Some(&first) = arguments.first() else {
            return Err(format!("`{name}`: a texture call without a texture"));
        };
        let Value::Texture(texture) = self.value(state, first)? else {
            return Err(format!(
                "`{name}`: a texture that is not a parameter of the kernel or shader"
            ));
        };
        let texture_index = texture;
        let texture = self.textures[texture].clone();
        let handle_type = if texture.storage {
            self.type_id(TypeKey::Image {
                storage: true,
                float: texture.float,
            })
        } else {
            self.type_id(TypeKey::SampledImage)
        };
        let handle = self.emit(state, op::LOAD, handle_type, &[texture.variable]);
        let color_type = self.ir_type(&IrType::Vector(4))?;
        let Some((operation, _)) = texture_functions::operation(function_name) else {
            return Err(format!(
                "`{name}`: `{function_name}` is not a texture operation"
            ));
        };
        if let Some((nearest, clamped)) = texture_functions::sampling(function_name) {
            if texture.storage {
                return Err(format!("`{name}`: sampling a texture the kernel writes"));
            }
            // Сэмплер — свойство привязки: одна текстура читается в точке входа одним способом.
            let sampling = Sampling { nearest, clamped };
            match texture.sampling {
                Some(earlier) if earlier != sampling => {
                    return Err(format!(
                        "`{}` reads one texture with both `{}` and `{}`: a texture has one sampler in a kernel or shader; pass the texture twice, one parameter for each way",
                        texture.entry,
                        earlier.method(),
                        sampling.method()
                    ));
                }
                _ => self.textures[texture_index].sampling = Some(sampling),
            }
            let point = self.id(state, arguments[1])?;
            if texture_functions::has_level(function_name) {
                let level = self.id(state, arguments[2])?;
                return Ok(Value::Id(
                    self.emit_level_sample(state, handle, point, level, nearest)?,
                ));
            }
            let float = self.type_id(TypeKey::Float);
            let zero = self.constant_bits(float, 0);
            return Ok(Value::Id(self.emit(
                state,
                op::IMAGE_SAMPLE_EXPLICIT_LOD,
                color_type,
                &[handle, point, image::LOD_OPERAND, zero],
            )));
        }
        // Картинка без сэмплера: размеры и точное чтение.
        let image_id = if texture.storage {
            handle
        } else {
            let image_type = self.type_id(TypeKey::Image {
                storage: false,
                float: false,
            });
            self.emit(state, op::IMAGE, image_type, &[handle])
        };
        let int2 = self.type_id(TypeKey::IntVector2);
        let int = self.type_id(TypeKey::Int { signed: true });
        let uint = self.uint_type();
        let int_zero = self.constant_bits(int, 0);
        let size = if texture.storage {
            self.emit(state, op::IMAGE_QUERY_SIZE, int2, &[image_id])
        } else {
            self.emit(state, op::IMAGE_QUERY_SIZE_LOD, int2, &[image_id, int_zero])
        };
        let mut dimensions = Vec::new();
        for axis in 0..2 {
            let signed = self.emit(state, op::COMPOSITE_EXTRACT, int, &[size, axis]);
            dimensions.push(self.emit(state, op::BITCAST, uint, &[signed]));
        }
        match operation {
            "Width" => return Ok(Value::Id(dimensions[0])),
            "Height" => return Ok(Value::Id(dimensions[1])),
            "Read" | "Write" => {}
            other => return Err(format!("`{name}`: unknown texture operation `{other}`")),
        }
        // Точка за краем — ловушка.
        let x = self.id(state, arguments[1])?;
        let y = self.id(state, arguments[2])?;
        let bool_type = self.bool_type();
        let x_outside = self.emit(
            state,
            op::U_GREATER_THAN_EQUAL,
            bool_type,
            &[x, dimensions[0]],
        );
        let y_outside = self.emit(
            state,
            op::U_GREATER_THAN_EQUAL,
            bool_type,
            &[y, dimensions[1]],
        );
        let outside = self.emit(state, op::LOGICAL_OR, bool_type, &[x_outside, y_outside]);
        self.trap_if(state, outside, trap_codes::POINT_OUTSIDE_TEXTURE);
        let signed_x = self.emit(state, op::BITCAST, int, &[x]);
        let signed_y = self.emit(state, op::BITCAST, int, &[y]);
        let point = self.emit(state, op::COMPOSITE_CONSTRUCT, int2, &[signed_x, signed_y]);
        if operation == "Write" {
            if !texture.storage {
                return Err(format!("`{name}`: writing a texture it only reads"));
            }
            let mut color = self.id(state, arguments[3])?;
            if let Some(bit) = texture.srgb_bit {
                color = self.srgb_storage_color(state, color, bit, false);
            }
            instruction(&mut state.words, op::IMAGE_WRITE, &[image_id, point, color]);
            return Ok(Value::Unit);
        }
        Ok(Value::Id(if texture.storage {
            let raw = self.emit(state, op::IMAGE_READ, color_type, &[image_id, point]);
            match texture.srgb_bit {
                Some(bit) => self.srgb_storage_color(state, raw, bit, true),
                None => raw,
            }
        } else {
            self.emit(
                state,
                op::IMAGE_FETCH,
                color_type,
                &[image_id, point, image::LOD_OPERAND, int_zero],
            )
        }))
    }

    /// `Sample…Level`: уровень выбирает сам шейдер по шагам эталона (`GpuTexture.Sample…Level`:
    /// ограничение 0…(уровней − 1), ближайший уровень `⌈λ + 0,5⌉ − 1` или смесь двух
    /// соседних), а видеокарта читает только целые уровни. Своё смешивание уровней драйвер
    /// так не подменит (видеокарты NVIDIA смешивают уровни не по правилам Vulkan).
    fn emit_level_sample(
        &mut self,
        state: &mut FunctionState,
        handle: u32,
        point: u32,
        level: u32,
        nearest: bool,
    ) -> Result<u32> {
        let float = self.type_id(TypeKey::Float);
        let int = self.type_id(TypeKey::Int { signed: true });
        let bool_type = self.bool_type();
        let color_type = self.ir_type(&IrType::Vector(4))?;
        let image_type = self.type_id(TypeKey::Image {
            storage: false,
            float: false,
        });
        let image_id = self.emit(state, op::IMAGE, image_type, &[handle]);
        let levels = self.emit(state, op::IMAGE_QUERY_LEVELS, int, &[image_id]);
        let levels = self.emit(state, op::CONVERT_S_TO_F, float, &[levels]);
        let one = self.float_value(1.0);
        let zero = self.float_value(0.0);
        let last = self.emit_exact(state, op::F_SUB, float, &[levels, one]);
        let positive = self.emit(state, op::F_ORD_GREATER_THAN, bool_type, &[level, zero]);
        let raised = self.emit(state, op::SELECT, float, &[positive, level, zero]);
        let above = self.emit(state, op::F_ORD_GREATER_THAN, bool_type, &[raised, last]);
        let lod = self.emit(state, op::SELECT, float, &[above, last, raised]);
        let sample = |generator: &mut Self, state: &mut FunctionState, at: u32| {
            generator.emit(
                state,
                op::IMAGE_SAMPLE_EXPLICIT_LOD,
                color_type,
                &[handle, point, image::LOD_OPERAND, at],
            )
        };
        if nearest {
            let half = self.float_value(0.5);
            let shifted = self.emit_exact(state, op::F_ADD, float, &[lod, half]);
            let ceiling = self.glsl_call(state, float, glsl::CEIL, &[shifted]);
            let chosen = self.emit_exact(state, op::F_SUB, float, &[ceiling, one]);
            return Ok(sample(self, state, chosen));
        }
        let floor = self.glsl_call(state, float, glsl::FLOOR, &[lod]);
        let fraction = self.emit_exact(state, op::F_SUB, float, &[lod, floor]);
        let lower = sample(self, state, floor);
        let next = self.emit_exact(state, op::F_ADD, float, &[floor, one]);
        let upper = sample(self, state, next);
        let rest = self.emit_exact(state, op::F_SUB, float, &[one, fraction]);
        let exact = self.emit(state, op::F_ORD_EQUAL, bool_type, &[fraction, zero]);
        let mut lanes = Vec::new();
        for lane in 0..4 {
            let low = self.emit(state, op::COMPOSITE_EXTRACT, float, &[lower, lane]);
            let high = self.emit(state, op::COMPOSITE_EXTRACT, float, &[upper, lane]);
            let low_part = self.emit_exact(state, op::F_MUL, float, &[low, rest]);
            let high_part = self.emit_exact(state, op::F_MUL, float, &[high, fraction]);
            let mixed = self.emit_exact(state, op::F_ADD, float, &[low_part, high_part]);
            lanes.push(self.emit(state, op::SELECT, float, &[exact, low, mixed]));
        }
        Ok(self.emit(state, op::COMPOSITE_CONSTRUCT, color_type, &lanes))
    }

    /// Цвет картинки хранения текстуры `GpuTexture`: если её бит в слове sRGB ядра стоит —
    /// красный, зелёный и синий раскодируются (`decode`) или кодируются по шагам
    /// `srgb::decode` / `srgb::encode`, как в эталоне.
    fn srgb_storage_color(
        &mut self,
        state: &mut FunctionState,
        color: u32,
        bit: u32,
        decode: bool,
    ) -> u32 {
        let uint = self.uint_type();
        let float = self.type_id(TypeKey::Float);
        let bool_type = self.bool_type();
        let mask = self.emit(state, op::LOAD, uint, &[self.srgb_mask]);
        let shift = self.uint_constant(bit);
        let shifted = self.emit(state, op::SHIFT_RIGHT_LOGICAL, uint, &[mask, shift]);
        let one = self.uint_constant(1);
        let flag = self.emit(state, op::BITWISE_AND, uint, &[shifted, one]);
        let zero = self.uint_constant(0);
        let flagged = self.emit(state, op::I_NOT_EQUAL, bool_type, &[flag, zero]);
        let mut lanes = Vec::new();
        for lane in 0..4 {
            let value = self.emit(state, op::COMPOSITE_EXTRACT, float, &[color, lane]);
            if lane == 3 {
                lanes.push(value);
                continue;
            }
            let converted = if decode {
                self.emit_srgb_decode(state, value)
            } else {
                self.emit_srgb_encode(state, value)
            };
            lanes.push(self.emit(state, op::SELECT, float, &[flagged, converted, value]));
        }
        let color_type = self.type_id(TypeKey::Vector(4));
        self.emit(state, op::COMPOSITE_CONSTRUCT, color_type, &lanes)
    }

    fn float_value(&mut self, value: f32) -> u32 {
        let float = self.type_id(TypeKey::Float);
        self.constant_bits(float, value.to_bits())
    }

    /// Шаги `srgb::decode`.
    fn emit_srgb_decode(&mut self, state: &mut FunctionState, c: u32) -> u32 {
        let float = self.type_id(TypeKey::Float);
        let bool_type = self.bool_type();
        let offset = self.float_value(srgb::OFFSET);
        let scale = self.float_value(srgb::SCALE);
        let shifted = self.emit_exact(state, op::F_ADD, float, &[c, offset]);
        let a = self.emit_exact(state, op::F_DIV, float, &[shifted, scale]);
        let s = self.emit_exact(state, op::F_MUL, float, &[a, a]);
        let mut y = self.float_value(1.0);
        let four = self.float_value(4.0);
        let five = self.float_value(5.0);
        for _ in 0..srgb::ROOT_STEPS {
            let square = self.emit_exact(state, op::F_MUL, float, &[y, y]);
            let fourth = self.emit_exact(state, op::F_MUL, float, &[square, square]);
            let scaled = self.emit_exact(state, op::F_MUL, float, &[four, y]);
            let ratio = self.emit_exact(state, op::F_DIV, float, &[s, fourth]);
            let sum = self.emit_exact(state, op::F_ADD, float, &[scaled, ratio]);
            y = self.emit_exact(state, op::F_DIV, float, &[sum, five]);
        }
        let curve = self.emit_exact(state, op::F_MUL, float, &[s, y]);
        let slope = self.float_value(srgb::LINEAR_SLOPE);
        let linear = self.emit_exact(state, op::F_DIV, float, &[c, slope]);
        let edge = self.float_value(srgb::DECODE_EDGE);
        let dark = self.emit(state, op::F_ORD_LESS_THAN_EQUAL, bool_type, &[c, edge]);
        self.emit(state, op::SELECT, float, &[dark, linear, curve])
    }

    /// Шаги `srgb::encode`.
    fn emit_srgb_encode(&mut self, state: &mut FunctionState, x: u32) -> u32 {
        let float = self.type_id(TypeKey::Float);
        let bool_type = self.bool_type();
        let one = self.float_value(1.0);
        let zero = self.float_value(0.0);
        let below = self.emit(state, op::F_ORD_LESS_THAN, bool_type, &[x, one]);
        let below_one = self.emit(state, op::SELECT, float, &[below, x, one]);
        let positive = self.emit(state, op::F_ORD_GREATER_THAN, bool_type, &[x, zero]);
        let v = self.emit(state, op::SELECT, float, &[positive, below_one, zero]);
        let mut y = self.float_value(1.0);
        let two = self.float_value(2.0);
        let three = self.float_value(3.0);
        for _ in 0..srgb::ROOT_STEPS {
            let square = self.emit_exact(state, op::F_MUL, float, &[y, y]);
            let scaled = self.emit_exact(state, op::F_MUL, float, &[two, y]);
            let ratio = self.emit_exact(state, op::F_DIV, float, &[v, square]);
            let sum = self.emit_exact(state, op::F_ADD, float, &[scaled, ratio]);
            y = self.emit_exact(state, op::F_DIV, float, &[sum, three]);
        }
        let square = self.emit_exact(state, op::F_MUL, float, &[y, y]);
        let product = self.emit_exact(state, op::F_MUL, float, &[v, square]);
        let root = self.glsl_call(state, float, glsl::SQRT, &[product]);
        let root = self.glsl_call(state, float, glsl::SQRT, &[root]);
        let scale = self.float_value(srgb::SCALE);
        let scaled = self.emit_exact(state, op::F_MUL, float, &[scale, root]);
        let offset = self.float_value(srgb::OFFSET);
        let curve = self.emit_exact(state, op::F_SUB, float, &[scaled, offset]);
        let slope = self.float_value(srgb::LINEAR_SLOPE);
        let linear = self.emit_exact(state, op::F_MUL, float, &[slope, v]);
        let edge = self.float_value(srgb::ENCODE_EDGE);
        let dark = self.emit(state, op::F_ORD_LESS_THAN_EQUAL, bool_type, &[v, edge]);
        self.emit(state, op::SELECT, float, &[dark, linear, curve])
    }

    /// Элемент `GpuArray<T>` по раскладке IR `{ region, items: array<T> }`.
    fn gpu_array_element(&self, value_type: &IrType) -> Option<IrType> {
        let IrType::Struct(id) = value_type else {
            return None;
        };
        let layout = &self.module.structs[id.0];
        if layout.name != "GpuArray" && layout.name != "GpuArrayAtomic" {
            return None;
        }
        match layout.fields.get(1) {
            Some((_, IrType::Array(element))) => Some((**element).clone()),
            _ => None,
        }
    }

    /// В памяти, общей с процессором, — только числа, векторы и структуры из них.
    fn require_buffer_type(&self, value_type: &IrType, kernel: &str) -> Result<()> {
        match value_type {
            IrType::Integer(integer) if integer.bits == 32 => Ok(()),
            IrType::Float32 | IrType::Vector(_) => Ok(()),
            IrType::Struct(id) => {
                for (_, field) in &self.module.structs[id.0].fields {
                    self.require_buffer_type(field, kernel)?;
                }
                Ok(())
            }
            other => Err(format!(
                "kernel `{kernel}`: `{other:?}` cannot be shared with the GPU yet (use 32-bit numbers, vectors and structs of them)"
            )),
        }
    }

    // ----- Функции -----

    fn function_id(&mut self, function: FunctionId) -> u32 {
        if let Some(&id) = self.function_ids.get(&function) {
            return id;
        }
        let id = self.new_id();
        self.function_ids.insert(function, id);
        self.pending.push(function);
        id
    }

    fn function_state<'f>(
        &mut self,
        function: &'f Function,
        buffers: Vec<Buffer>,
        return_type: Option<u32>,
    ) -> Result<FunctionState<'f>> {
        let block_count = function.blocks.len();
        let mut labels = Vec::new();
        for _ in 0..block_count {
            labels.push(self.new_id());
        }
        let mut block_parameters = Vec::new();
        let mut values = HashMap::new();
        for (index, block) in function.blocks.iter().enumerate() {
            let mut parameters = Vec::new();
            // Параметры входного блока — параметры функции (их задаёт вызывающий).
            if index != 0 {
                for parameter in &block.parameters {
                    let type_id = self.ir_type(function.value_type(*parameter))?;
                    let id = self.new_id();
                    values.insert(*parameter, Value::Id(id));
                    parameters.push((id, type_id));
                }
            }
            block_parameters.push(parameters);
        }
        Ok(FunctionState {
            function,
            values,
            variables: Vec::new(),
            exit_labels: labels.clone(),
            labels,
            bodies: vec![Vec::new(); block_count],
            incoming: vec![Vec::new(); block_count],
            block_parameters,
            constructs: function.constructs.iter().copied().collect(),
            buffers,
            group: None,
            return_type,
            words: Vec::new(),
            label: 0,
        })
    }

    /// Обычная функция, которую вызывает код видеокарты.
    fn emit_function(&mut self, id: FunctionId) -> Result<()> {
        let module = self.module;
        let function = &module.functions[id.0];
        let result = self.ir_type(&function.return_type)?;
        let returns_value = function.return_type != IrType::Unit;
        // Отрезок ядра с обменом видит массивы и общую память своего ядра.
        let binding = self.segment_bindings.get(&id).cloned();
        let buffers = binding
            .as_ref()
            .map(|(_, buffers)| buffers.clone())
            .unwrap_or_default();
        let mut state = self.function_state(function, buffers, returns_value.then_some(result))?;
        let mut parameter_words = Vec::new();
        let mut parameter_types = Vec::new();
        for (position, parameter) in function.parameters.iter().enumerate() {
            if let Some((bindings, _)) = &binding
                && let Some(Some(value)) = bindings.get(position)
            {
                state.values.insert(*parameter, *value);
                continue;
            }
            let parameter_type = function.value_type(*parameter).clone();
            let (type_id, value) = match &parameter_type {
                IrType::Pointer(pointee) => {
                    let pointee = self.ir_type(pointee)?;
                    let pointer = self.pointer_type(storage::FUNCTION, pointee);
                    let id = self.new_id();
                    (
                        pointer,
                        Value::Pointer {
                            id,
                            class: storage::FUNCTION,
                        },
                    )
                }
                other => {
                    let type_id = self.ir_type(other)?;
                    (type_id, Value::Id(self.new_id()))
                }
            };
            let value_id = match value {
                Value::Id(id) | Value::Pointer { id, .. } => id,
                _ => unreachable!("параметр — значение или указатель"),
            };
            instruction(
                &mut parameter_words,
                op::FUNCTION_PARAMETER,
                &[type_id, value_id],
            );
            parameter_types.push(type_id);
            state.values.insert(*parameter, value);
        }
        let function_type = self.type_id(TypeKey::Function {
            result,
            parameters: parameter_types,
        });
        let function_id = self.function_id(id);
        self.name(function_id, &function.name.clone());
        self.emit_blocks(&mut state)?;
        self.finish_function(
            &mut state,
            function_id,
            result,
            function_type,
            &parameter_words,
            None,
        );
        Ok(())
    }

    /// Собирает функцию: заголовок, входной блок с переменными, блоки с `OpPhi`.
    fn finish_function(
        &mut self,
        state: &mut FunctionState,
        id: u32,
        result: u32,
        function_type: u32,
        parameters: &[u32],
        prologue: Option<(u32, Vec<u32>, u32)>,
    ) {
        instruction(
            &mut self.functions,
            op::FUNCTION,
            &[result, id, 0, function_type],
        );
        self.functions.extend_from_slice(parameters);
        // Входной блок: переменные функции и переход к первому блоку (у точки входа — пролог).
        let entry = self.new_id();
        instruction(&mut self.functions, op::LABEL, &[entry]);
        self.functions.extend_from_slice(&state.variables);
        let mut entry_exit = entry;
        match prologue {
            Some((label, words, tail)) => {
                instruction(&mut self.functions, op::BRANCH, &[label]);
                instruction(&mut self.functions, op::LABEL, &[label]);
                self.functions.extend(words);
                entry_exit = tail;
            }
            None => {
                instruction(&mut self.functions, op::BRANCH, &[state.labels[0]]);
            }
        }
        // У входного блока IR вход — из пролога (параметров у него нет).
        let _ = entry_exit;
        for block in 0..state.labels.len() {
            instruction(&mut self.functions, op::LABEL, &[state.labels[block]]);
            for (position, (parameter, type_id)) in state.block_parameters[block].iter().enumerate()
            {
                let mut operands = vec![*type_id, *parameter];
                for (arguments, from) in &state.incoming[block] {
                    if let Some(argument) = arguments.get(position) {
                        operands.push(*argument);
                        operands.push(*from);
                    }
                }
                instruction(&mut self.functions, op::PHI, &operands);
            }
            self.functions.extend_from_slice(&state.bodies[block]);
        }
        instruction(&mut self.functions, op::FUNCTION_END, &[]);
    }

    fn emit_blocks(&mut self, state: &mut FunctionState) -> Result<()> {
        for block in 0..state.labels.len() {
            state.label = state.labels[block];
            state.words = Vec::new();
            let instructions = state.function.blocks[block].instructions.clone();
            for instruction_item in &instructions {
                let value = self.emit_operation(
                    state,
                    instruction_item.result,
                    &instruction_item.operation,
                )?;
                state.values.insert(instruction_item.result, value);
            }
            let terminator = state.function.blocks[block].terminator.clone();
            self.emit_terminator(state, BlockId(block), &terminator)?;
            state.exit_labels[block] = state.label;
            state.bodies[block] = std::mem::take(&mut state.words);
        }
        Ok(())
    }

    /// Новая метка внутри блока IR (после развилки проверки).
    fn start_label(&mut self, state: &mut FunctionState, label: u32) {
        instruction(&mut state.words, op::LABEL, &[label]);
        state.label = label;
    }

    /// Команда с результатом: `opcode тип результат операнды...`.
    fn emit(
        &mut self,
        state: &mut FunctionState,
        opcode: u16,
        type_id: u32,
        operands: &[u32],
    ) -> u32 {
        let result = self.new_id();
        let mut words = vec![type_id, result];
        words.extend_from_slice(operands);
        instruction(&mut state.words, opcode, &words);
        result
    }

    /// Дробная арифметика без склейки с соседними командами (`NoContraction`): ответ — как
    /// на процессоре.
    fn emit_exact(
        &mut self,
        state: &mut FunctionState,
        opcode: u16,
        type_id: u32,
        operands: &[u32],
    ) -> u32 {
        let result = self.emit(state, opcode, type_id, operands);
        self.decorate(result, &[decoration::NO_CONTRACTION]);
        result
    }

    fn value(&self, state: &FunctionState, value: ValueId) -> Result<Value> {
        state
            .values
            .get(&value)
            .copied()
            .ok_or_else(|| format!("`{}` uses a value before it is known", state.function.name))
    }

    fn id(&self, state: &FunctionState, value: ValueId) -> Result<u32> {
        match self.value(state, value)? {
            Value::Id(id) | Value::Pointer { id, .. } => Ok(id),
            other => Err(format!(
                "`{}`: a GPU array cannot be used as a value here ({other:?})",
                state.function.name
            )),
        }
    }

    /// Ловушка: в буфер ловушек неделимым «минимумом» пишется `номер потока · 16 + код`
    /// (начальное значение — `0xFFFFFFFF`): после запуска там ловушка потока с наименьшим
    /// номером — на любой видеокарте, как бы потоки ни шли. Затем отметка «была ловушка»
    /// и выход из функции.
    fn emit_trap(&mut self, state: &mut FunctionState, code: u32) {
        let uint = self.uint_type();
        let pointer_type = self.pointer_type(storage::STORAGE_BUFFER, uint);
        let code_id = self.uint_constant(code);
        let zero = self.uint_constant(0);
        let four = self.uint_constant(4);
        let device_scope = self.uint_constant(1);
        let relaxed = self.uint_constant(0);
        let record_pointer = self.new_id();
        instruction(
            &mut state.words,
            op::ACCESS_CHAIN,
            &[pointer_type, record_pointer, self.trap_buffer, zero],
        );
        let index = self.emit(state, op::LOAD, uint, &[self.thread_index]);
        let shifted = self.emit(state, op::SHIFT_LEFT_LOGICAL, uint, &[index, four]);
        let key = self.emit(state, op::BITWISE_OR, uint, &[shifted, code_id]);
        self.emit(
            state,
            op::ATOMIC_U_MIN,
            uint,
            &[record_pointer, device_scope, relaxed, key],
        );
        let true_value = self.bool_constant(true);
        instruction(&mut state.words, op::STORE, &[self.trapped, true_value]);
        self.emit_leave(state);
    }

    /// Выход из функции, когда ловушка уже записана.
    fn emit_leave(&mut self, state: &mut FunctionState) {
        match state.return_type {
            Some(type_id) => {
                let undefined = self.undefined(type_id);
                instruction(&mut state.words, op::RETURN_VALUE, &[undefined]);
            }
            None => instruction(&mut state.words, op::RETURN, &[]),
        }
    }

    /// Неделимая операция с элементом `GpuArrayAtomic`. Область — всё устройство, порядок
    /// памяти — самый слабый: другие данные потоки ядра друг другу не показывают (свой
    /// элемент `exclusive`-массива, `shared` — только чтение), так что упорядочивать
    /// нечего, кроме самой ячейки.
    fn emit_atomic(
        &mut self,
        state: &mut FunctionState,
        operation: &Operation,
        pointer: u32,
        result_type: &IrType,
    ) -> Result<Value> {
        use intermediate_representation::AtomicOperation;
        let scope = self.uint_constant(1);
        let relaxed = self.uint_constant(0);
        match operation {
            Operation::AtomicLoad { .. } => {
                let type_id = self.ir_type(result_type)?;
                Ok(Value::Id(self.emit(
                    state,
                    op::ATOMIC_LOAD,
                    type_id,
                    &[pointer, scope, relaxed],
                )))
            }
            Operation::AtomicStore { value, .. } => {
                let value = self.id(state, *value)?;
                instruction(
                    &mut state.words,
                    op::ATOMIC_STORE,
                    &[pointer, scope, relaxed, value],
                );
                Ok(Value::Unit)
            }
            Operation::AtomicUpdate {
                operation, value, ..
            } => {
                let signed = matches!(result_type, IrType::Integer(integer) if integer.is_signed);
                let opcode = match (operation, signed) {
                    (AtomicOperation::WrappingAdd, _) => op::ATOMIC_I_ADD,
                    (AtomicOperation::WrappingSubtract, _) => op::ATOMIC_I_SUB,
                    (AtomicOperation::Exchange, _) => op::ATOMIC_EXCHANGE,
                    (AtomicOperation::Minimum, true) => op::ATOMIC_S_MIN,
                    (AtomicOperation::Minimum, false) => op::ATOMIC_U_MIN,
                    (AtomicOperation::Maximum, true) => op::ATOMIC_S_MAX,
                    (AtomicOperation::Maximum, false) => op::ATOMIC_U_MAX,
                };
                let type_id = self.ir_type(result_type)?;
                let value = self.id(state, *value)?;
                Ok(Value::Id(self.emit(
                    state,
                    opcode,
                    type_id,
                    &[pointer, scope, relaxed, value],
                )))
            }
            Operation::AtomicCompareExchange {
                expected, desired, ..
            } => {
                let type_id = self.ir_type(result_type)?;
                let expected = self.id(state, *expected)?;
                let desired = self.id(state, *desired)?;
                Ok(Value::Id(self.emit(
                    state,
                    op::ATOMIC_COMPARE_EXCHANGE,
                    type_id,
                    &[pointer, scope, relaxed, relaxed, desired, expected],
                )))
            }
            _ => Err("not an atomic operation".to_string()),
        }
    }

    /// Барьер группы: все потоки дошли, общая память видна всем.
    fn emit_barrier(&mut self, state: &mut FunctionState) {
        let workgroup = self.uint_constant(2);
        // AcquireRelease | WorkgroupMemory.
        let semantics = self.uint_constant(0x8 | 0x100);
        instruction(
            &mut state.words,
            op::CONTROL_BARRIER,
            &[workgroup, workgroup, semantics],
        );
    }

    /// Обмен: живой поток кладёт значение в свою ячейку (закончивший — ноль), затем вся
    /// группа ждёт. Обмен в цикле сначала ждёт, пока все дочитают прошлые значения.
    fn emit_group_share(
        &mut self,
        state: &mut FunctionState,
        group: GroupEmission,
        tile: usize,
        value: ValueId,
        repeated: bool,
    ) -> Result<Value> {
        let tile = self.tiles[group.tile_base + tile].clone();
        if repeated {
            self.emit_barrier(state);
        }
        let element = self.ir_type(&tile.element)?;
        let pointer_type = self.pointer_type(storage::WORKGROUP, element);
        let pointer = self.emit(
            state,
            op::ACCESS_CHAIN,
            pointer_type,
            &[tile.variable, group.local_index],
        );
        let value = self.id(state, value)?;
        let bool_type = self.bool_type();
        let alive = self.emit(state, op::LOAD, bool_type, &[self.active]);
        let store_label = self.new_id();
        let zero_label = self.new_id();
        let merge = self.new_id();
        instruction(&mut state.words, op::SELECTION_MERGE, &[merge, 0]);
        instruction(
            &mut state.words,
            op::BRANCH_CONDITIONAL,
            &[alive, store_label, zero_label],
        );
        self.start_label(state, store_label);
        instruction(&mut state.words, op::STORE, &[pointer, value]);
        instruction(&mut state.words, op::BRANCH, &[merge]);
        self.start_label(state, zero_label);
        let zero = self.null(element);
        instruction(&mut state.words, op::STORE, &[pointer, zero]);
        instruction(&mut state.words, op::BRANCH, &[merge]);
        self.start_label(state, merge);
        self.emit_barrier(state);
        Ok(Value::Unit)
    }

    /// Вызов отрезка ядра с обменом — только у живого потока. Отрезок отвечает `false`,
    /// если поток закончил; ловушка тоже кончает поток. Массивы и общую память ядра
    /// отрезок видит сам — они не передаются.
    fn emit_segment_call(
        &mut self,
        state: &mut FunctionState,
        function: FunctionId,
        arguments: &[ValueId],
    ) -> Result<Value> {
        let bool_type = self.bool_type();
        let alive = self.emit(state, op::LOAD, bool_type, &[self.active]);
        let call_label = self.new_id();
        let merge = self.new_id();
        instruction(&mut state.words, op::SELECTION_MERGE, &[merge, 0]);
        instruction(
            &mut state.words,
            op::BRANCH_CONDITIONAL,
            &[alive, call_label, merge],
        );
        self.start_label(state, call_label);
        let mut bindings = Vec::new();
        let mut operands = Vec::new();
        let mut write_back = Vec::new();
        for argument in arguments {
            match self.value(state, *argument)? {
                value @ (Value::Buffer(_)
                | Value::BufferPointer(_)
                | Value::GroupTile(_)
                | Value::Texture(_)
                | Value::TexturePointer(_)) => {
                    bindings.push(Some(value));
                }
                Value::Pointer { id, .. } => {
                    let IrType::Pointer(pointee) = state.function.value_type(*argument).clone()
                    else {
                        return Err("a pointer argument of unknown type".to_string());
                    };
                    let pointee = self.ir_type(&pointee)?;
                    let pointer_type = self.pointer_type(storage::FUNCTION, pointee);
                    let temporary = self.new_id();
                    instruction(
                        &mut state.variables,
                        op::VARIABLE,
                        &[pointer_type, temporary, storage::FUNCTION],
                    );
                    let current = self.emit(state, op::LOAD, pointee, &[id]);
                    instruction(&mut state.words, op::STORE, &[temporary, current]);
                    operands.push(temporary);
                    write_back.push((temporary, id, pointee));
                    bindings.push(None);
                }
                Value::Id(id) => {
                    operands.push(id);
                    bindings.push(None);
                }
                other => {
                    return Err(format!(
                        "`{}`: {other:?} cannot be passed to a part of the kernel",
                        state.function.name
                    ));
                }
            }
        }
        self.segment_bindings
            .insert(function, (bindings, state.buffers.clone()));
        let callee = self.function_id(function);
        let returned = self.new_id();
        let mut words = vec![bool_type, returned, callee];
        words.extend(&operands);
        instruction(&mut state.words, op::FUNCTION_CALL, &words);
        for (temporary, original, pointee) in write_back {
            let value = self.emit(state, op::LOAD, pointee, &[temporary]);
            instruction(&mut state.words, op::STORE, &[original, value]);
        }
        let trapped = self.emit(state, op::LOAD, bool_type, &[self.trapped]);
        let no = self.bool_constant(false);
        let still_alive = self.emit(state, op::SELECT, bool_type, &[trapped, no, returned]);
        instruction(&mut state.words, op::STORE, &[self.active, still_alive]);
        instruction(&mut state.words, op::BRANCH, &[merge]);
        self.start_label(state, merge);
        Ok(Value::Unit)
    }

    /// `if (condition) { ловушка }` — развилка со своей точкой слияния.
    fn trap_if(&mut self, state: &mut FunctionState, condition: u32, code: u32) {
        let trap = self.new_id();
        let continue_label = self.new_id();
        instruction(&mut state.words, op::SELECTION_MERGE, &[continue_label, 0]);
        instruction(
            &mut state.words,
            op::BRANCH_CONDITIONAL,
            &[condition, trap, continue_label],
        );
        self.start_label(state, trap);
        self.emit_trap(state, code);
        self.start_label(state, continue_label);
    }

    // ----- Команды -----

    fn emit_operation(
        &mut self,
        state: &mut FunctionState,
        result: ValueId,
        operation: &Operation,
    ) -> Result<Value> {
        let result_type = state.function.value_type(result).clone();
        let name = state.function.name.clone();
        match operation {
            Operation::Constant(constant) => self.emit_constant(constant, &result_type),
            // Обращение процессора к памяти видеокарты: в коде самой видеокарты — ничего.
            Operation::GpuHostAccess { .. } => Ok(Value::Id(self.bool_constant(false))),
            Operation::Unary { operator, operand } => {
                let operand_type = state.function.value_type(*operand).clone();
                let value = self.id(state, *operand)?;
                let type_id = self.ir_type(&result_type)?;
                Ok(Value::Id(match (operator, &operand_type) {
                    (UnaryOperator::LogicalNot, _)
                    | (UnaryOperator::BitwiseNot, IrType::Boolean) => {
                        self.emit(state, op::LOGICAL_NOT, type_id, &[value])
                    }
                    (UnaryOperator::BitwiseNot, _) => self.emit(state, op::NOT, type_id, &[value]),
                    (UnaryOperator::Negate, IrType::Integer(integer)) => {
                        if integer.is_signed {
                            let minimum = self.constant_bits(type_id, 0x8000_0000);
                            let bool_type = self.bool_type();
                            let is_minimum =
                                self.emit(state, op::I_EQUAL, bool_type, &[value, minimum]);
                            self.trap_if(state, is_minimum, trap_codes::OVERFLOW);
                            self.emit(state, op::S_NEGATE, type_id, &[value])
                        } else {
                            // `-x` у беззнакового — переполнение, кроме нуля.
                            let zero = self.constant_bits(type_id, 0);
                            let bool_type = self.bool_type();
                            let nonzero =
                                self.emit(state, op::I_NOT_EQUAL, bool_type, &[value, zero]);
                            self.trap_if(state, nonzero, trap_codes::OVERFLOW);
                            zero
                        }
                    }
                    (UnaryOperator::Negate, _) => self.emit(state, op::F_NEGATE, type_id, &[value]),
                }))
            }
            Operation::Binary {
                operator,
                mode,
                left,
                right,
            } => self.emit_binary(state, *operator, *mode, *left, *right, &result_type),
            Operation::Compare {
                comparison,
                left,
                right,
            } => {
                let operand_type = state.function.value_type(*left).clone();
                let left = self.id(state, *left)?;
                let right = self.id(state, *right)?;
                let bool_type = self.bool_type();
                let opcode = match (&operand_type, comparison) {
                    (IrType::Boolean, Comparison::Equal) => op::LOGICAL_EQUAL,
                    (IrType::Boolean, Comparison::NotEqual) => op::LOGICAL_NOT_EQUAL,
                    (IrType::Float32, Comparison::Equal) => op::F_ORD_EQUAL,
                    (IrType::Float32, Comparison::NotEqual) => op::F_UNORD_NOT_EQUAL,
                    (IrType::Float32, Comparison::Less) => op::F_ORD_LESS_THAN,
                    (IrType::Float32, Comparison::LessOrEqual) => op::F_ORD_LESS_THAN_EQUAL,
                    (IrType::Float32, Comparison::Greater) => op::F_ORD_GREATER_THAN,
                    (IrType::Float32, Comparison::GreaterOrEqual) => op::F_ORD_GREATER_THAN_EQUAL,
                    (IrType::Integer(_), Comparison::Equal) => op::I_EQUAL,
                    (IrType::Integer(_), Comparison::NotEqual) => op::I_NOT_EQUAL,
                    (IrType::Integer(integer), comparison) => {
                        let signed = integer.is_signed && *integer != INDEX;
                        match (comparison, signed) {
                            (Comparison::Less, true) => op::S_LESS_THAN,
                            (Comparison::Less, false) => op::U_LESS_THAN,
                            (Comparison::LessOrEqual, true) => op::S_LESS_THAN_EQUAL,
                            (Comparison::LessOrEqual, false) => op::U_LESS_THAN_EQUAL,
                            (Comparison::Greater, true) => op::S_GREATER_THAN,
                            (Comparison::Greater, false) => op::U_GREATER_THAN,
                            (Comparison::GreaterOrEqual, true) => op::S_GREATER_THAN_EQUAL,
                            _ => op::U_GREATER_THAN_EQUAL,
                        }
                    }
                    (other, _) => {
                        return Err(format!("`{name}`: comparing `{other:?}` on the GPU"));
                    }
                };
                Ok(Value::Id(self.emit(
                    state,
                    opcode,
                    bool_type,
                    &[left, right],
                )))
            }
            Operation::Convert { value, mode } => {
                self.emit_convert(state, *value, *mode, &result_type)
            }
            Operation::MakeStruct { fields, .. } => {
                let type_id = self.ir_type(&result_type)?;
                let mut operands = Vec::new();
                for field in fields {
                    operands.push(self.id(state, *field)?);
                }
                Ok(Value::Id(self.emit(
                    state,
                    op::COMPOSITE_CONSTRUCT,
                    type_id,
                    &operands,
                )))
            }
            Operation::ExtractField { value, field } => match self.value(state, *value)? {
                Value::Buffer(buffer) if *field == 1 => Ok(Value::Items(buffer)),
                Value::Buffer(_) => Ok(Value::Unit),
                Value::Id(id) => {
                    let type_id = self.ir_type(&result_type)?;
                    Ok(Value::Id(self.emit(
                        state,
                        op::COMPOSITE_EXTRACT,
                        type_id,
                        &[id, *field as u32],
                    )))
                }
                other => Err(format!("`{name}`: a field of {other:?} on the GPU")),
            },
            Operation::MakeVariant {
                layout,
                variant,
                payload,
            } => {
                let type_id = self.enum_type(*layout)?;
                let mut members = vec![self.uint_constant(*variant as u32)];
                let variants = self.module.enums[layout.0].variants.clone();
                for (index, other) in variants.iter().enumerate() {
                    for (field, field_type) in other.payload.iter().enumerate() {
                        if index == *variant {
                            members.push(self.id(state, payload[field])?);
                        } else {
                            let field_type = self.ir_type(field_type)?;
                            members.push(self.undefined(field_type));
                        }
                    }
                }
                Ok(Value::Id(self.emit(
                    state,
                    op::COMPOSITE_CONSTRUCT,
                    type_id,
                    &members,
                )))
            }
            Operation::VariantTag { value } => {
                let id = self.id(state, *value)?;
                let uint = self.uint_type();
                Ok(Value::Id(self.emit(
                    state,
                    op::COMPOSITE_EXTRACT,
                    uint,
                    &[id, 0],
                )))
            }
            Operation::ExtractVariantField {
                value,
                variant,
                field,
            } => {
                let IrType::Enum(layout) = state.function.value_type(*value).clone() else {
                    return Err(format!("`{name}`: variant data of a non-enum"));
                };
                let id = self.id(state, *value)?;
                let member = self.variant_member(layout, *variant, *field);
                let type_id = self.ir_type(&result_type)?;
                Ok(Value::Id(self.emit(
                    state,
                    op::COMPOSITE_EXTRACT,
                    type_id,
                    &[id, member],
                )))
            }
            Operation::StackSlot { slot_type } => {
                let pointee = self.ir_type(slot_type)?;
                let pointer = self.pointer_type(storage::FUNCTION, pointee);
                let id = self.new_id();
                instruction(
                    &mut state.variables,
                    op::VARIABLE,
                    &[pointer, id, storage::FUNCTION],
                );
                Ok(Value::Pointer {
                    id,
                    class: storage::FUNCTION,
                })
            }
            Operation::Load { pointer } => match self.value(state, *pointer)? {
                Value::BufferPointer(buffer) => Ok(Value::Buffer(buffer)),
                Value::TexturePointer(texture) => Ok(Value::Texture(texture)),
                Value::Pointer { id, class } => {
                    let type_id = self.pointee_type(class, &result_type)?;
                    let loaded = self.emit(state, op::LOAD, type_id, &[id]);
                    if matches!(class, storage::STORAGE_BUFFER | storage::PUSH_CONSTANT) {
                        Ok(Value::Id(self.internal_layout_of(
                            state,
                            loaded,
                            &result_type,
                        )?))
                    } else {
                        Ok(Value::Id(loaded))
                    }
                }
                other => Err(format!("`{name}`: loading from {other:?}")),
            },
            Operation::Store { pointer, value } => {
                let Value::Pointer { id, class } = self.value(state, *pointer)? else {
                    return Err(format!("`{name}`: storing into a GPU array as a whole"));
                };
                let value_type = state.function.value_type(*value).clone();
                let mut value = self.id(state, *value)?;
                if class == storage::STORAGE_BUFFER {
                    value = self.external_layout_of(state, value, &value_type)?;
                }
                instruction(&mut state.words, op::STORE, &[id, value]);
                Ok(Value::Unit)
            }
            Operation::AtomicLoad { pointer, .. }
            | Operation::AtomicStore { pointer, .. }
            | Operation::AtomicUpdate { pointer, .. }
            | Operation::AtomicCompareExchange { pointer, .. } => {
                let Value::Pointer {
                    id: pointer_id,
                    class: storage::STORAGE_BUFFER,
                } = self.value(state, *pointer)?
                else {
                    return Err(format!(
                        "`{name}`: atomic operations on the GPU work on `GpuArrayAtomic` elements"
                    ));
                };
                self.emit_atomic(state, operation, pointer_id, &result_type)
            }
            Operation::FieldAddress { pointer, field } => {
                let Value::Pointer { id, class } = self.value(state, *pointer)? else {
                    return Err(format!("`{name}`: a field address of a GPU array"));
                };
                let IrType::Pointer(pointee) = &result_type else {
                    return Err(format!("`{name}`: a field address that is not a pointer"));
                };
                let pointee = self.pointee_type(class, pointee)?;
                let pointer_type = self.pointer_type(class, pointee);
                let field = self.uint_constant(*field as u32);
                Ok(Value::Pointer {
                    id: self.emit(state, op::ACCESS_CHAIN, pointer_type, &[id, field]),
                    class,
                })
            }
            Operation::ArrayCount { array }
                if matches!(self.value(state, *array)?, Value::GroupTile(_)) =>
            {
                let Value::GroupTile(tile) = self.value(state, *array)? else {
                    unreachable!("проверено выше");
                };
                Ok(Value::Id(self.uint_constant(self.tiles[tile].count)))
            }
            Operation::ArrayElementAddress { array, index }
                if matches!(self.value(state, *array)?, Value::GroupTile(_)) =>
            {
                let Value::GroupTile(tile) = self.value(state, *array)? else {
                    unreachable!("проверено выше");
                };
                let tile = self.tiles[tile].clone();
                let index = self.id(state, *index)?;
                let count = self.uint_constant(tile.count);
                let bool_type = self.bool_type();
                let outside =
                    self.emit(state, op::U_GREATER_THAN_EQUAL, bool_type, &[index, count]);
                self.trap_if(state, outside, trap_codes::INDEX_OUT_OF_BOUNDS);
                let element = self.ir_type(&tile.element)?;
                let pointer_type = self.pointer_type(storage::WORKGROUP, element);
                Ok(Value::Pointer {
                    id: self.emit(
                        state,
                        op::ACCESS_CHAIN,
                        pointer_type,
                        &[tile.variable, index],
                    ),
                    class: storage::WORKGROUP,
                })
            }
            Operation::GroupTile { tile } => {
                let Some(group) = state.group else {
                    return Err(format!("`{name}`: group memory outside a kernel"));
                };
                Ok(Value::GroupTile(group.tile_base + *tile as usize))
            }
            Operation::GroupShare {
                tile,
                value,
                repeated,
            } => {
                let Some(group) = state.group else {
                    return Err(format!("`{name}`: group memory outside a kernel"));
                };
                self.emit_group_share(state, group, *tile as usize, *value, *repeated)
            }
            Operation::Call {
                function,
                arguments,
            } if state.group.is_some() && self.segments.contains(function) => {
                self.emit_segment_call(state, *function, arguments)
            }
            Operation::ArrayCount { array } => {
                let Value::Items(buffer) = self.value(state, *array)? else {
                    return Err(format!("`{name}`: only GPU arrays exist on the GPU"));
                };
                let uint = self.uint_type();
                let variable = state.buffers[buffer].variable;
                Ok(Value::Id(self.emit(
                    state,
                    op::ARRAY_LENGTH,
                    uint,
                    &[variable, 0],
                )))
            }
            Operation::ArrayElementAddress { array, index } => {
                let Value::Items(buffer) = self.value(state, *array)? else {
                    return Err(format!("`{name}`: only GPU arrays exist on the GPU"));
                };
                let index = self.id(state, *index)?;
                let uint = self.uint_type();
                let variable = state.buffers[buffer].variable;
                let count = self.emit(state, op::ARRAY_LENGTH, uint, &[variable, 0]);
                let bool_type = self.bool_type();
                let outside =
                    self.emit(state, op::U_GREATER_THAN_EQUAL, bool_type, &[index, count]);
                self.trap_if(state, outside, trap_codes::INDEX_OUT_OF_BOUNDS);
                let element = state.buffers[buffer].element.clone();
                let element = self.external_type(&element)?;
                let pointer_type = self.pointer_type(storage::STORAGE_BUFFER, element);
                let zero = self.uint_constant(0);
                Ok(Value::Pointer {
                    id: self.emit(
                        state,
                        op::ACCESS_CHAIN,
                        pointer_type,
                        &[variable, zero, index],
                    ),
                    class: storage::STORAGE_BUFFER,
                })
            }
            Operation::Call {
                function,
                arguments,
            } => self.emit_call(state, *function, arguments, &result_type),
            Operation::Math {
                function,
                arguments,
            } => self.emit_math(state, *function, arguments, &result_type),
            Operation::MakeVector { lanes } => {
                let type_id = self.ir_type(&result_type)?;
                let mut operands = Vec::new();
                for lane in lanes {
                    operands.push(self.id(state, *lane)?);
                }
                Ok(Value::Id(self.emit(
                    state,
                    op::COMPOSITE_CONSTRUCT,
                    type_id,
                    &operands,
                )))
            }
            Operation::VectorLane { vector, lane } => {
                let vector = self.id(state, *vector)?;
                let type_id = self.ir_type(&result_type)?;
                Ok(Value::Id(self.emit(
                    state,
                    op::COMPOSITE_EXTRACT,
                    type_id,
                    &[vector, *lane as u32],
                )))
            }
            Operation::ReplaceVectorLane {
                vector,
                lane,
                value,
            } => {
                let vector = self.id(state, *vector)?;
                let value = self.id(state, *value)?;
                let type_id = self.ir_type(&result_type)?;
                Ok(Value::Id(self.emit(
                    state,
                    op::COMPOSITE_INSERT,
                    type_id,
                    &[value, vector, *lane as u32],
                )))
            }
            other => Err(format!(
                "`{name}` uses `{other:?}`, which the GPU cannot run"
            )),
        }
    }

    fn emit_constant(&mut self, constant: &Constant, value_type: &IrType) -> Result<Value> {
        Ok(match (constant, value_type) {
            (Constant::Unit, _) => Value::Unit,
            (Constant::Boolean(value), _) => Value::Id(self.bool_constant(*value)),
            (Constant::Integer(value), IrType::Integer(integer)) => {
                let type_id = self.ir_type(value_type)?;
                let bits = if integer.is_signed && *integer != INDEX {
                    i32::try_from(*value).map(|value| value as u32).ok()
                } else {
                    u32::try_from(*value).ok()
                };
                let Some(bits) = bits else {
                    return Err(format!(
                        "the number {value} does not fit 32 bits on the GPU"
                    ));
                };
                Value::Id(self.constant_bits(type_id, bits))
            }
            (Constant::Integer(value), IrType::Float32) => {
                let type_id = self.ir_type(value_type)?;
                Value::Id(self.constant_bits(type_id, (*value as f32).to_bits()))
            }
            (Constant::Float(value), IrType::Float32) => {
                let type_id = self.ir_type(value_type)?;
                Value::Id(self.constant_bits(type_id, (*value as f32).to_bits()))
            }
            (other, _) => return Err(format!("the constant {other:?} is not for the GPU")),
        })
    }

    fn emit_binary(
        &mut self,
        state: &mut FunctionState,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: ValueId,
        right: ValueId,
        result_type: &IrType,
    ) -> Result<Value> {
        let left_type = state.function.value_type(left).clone();
        let right_type = state.function.value_type(right).clone();
        let mut left = self.id(state, left)?;
        let mut right = self.id(state, right)?;
        let type_id = self.ir_type(&left_type)?;
        match &left_type {
            IrType::Boolean => {
                let opcode = match operator {
                    BinaryOperator::BitwiseAnd => op::LOGICAL_AND,
                    BinaryOperator::BitwiseOr => op::LOGICAL_OR,
                    BinaryOperator::BitwiseXor => op::LOGICAL_NOT_EQUAL,
                    other => return Err(format!("`{other:?}` on booleans")),
                };
                Ok(Value::Id(self.emit(state, opcode, type_id, &[left, right])))
            }
            IrType::Float32 | IrType::Vector(_) => {
                // Вектор и число: число растягивается на все места.
                if let (IrType::Vector(lanes), IrType::Float32) = (&left_type, &right_type) {
                    right = self.emit(
                        state,
                        op::COMPOSITE_CONSTRUCT,
                        type_id,
                        &vec![right; *lanes as usize],
                    );
                }
                if let (IrType::Float32, IrType::Vector(lanes)) = (&left_type, &right_type) {
                    let vector_type = self.ir_type(&right_type)?;
                    left = self.emit(
                        state,
                        op::COMPOSITE_CONSTRUCT,
                        vector_type,
                        &vec![left; *lanes as usize],
                    );
                }
                let result = self.ir_type(result_type)?;
                if operator == BinaryOperator::Remainder {
                    return Ok(Value::Id(self.emit_float_remainder(
                        state,
                        left,
                        right,
                        result_type,
                    )?));
                }
                let opcode = match operator {
                    BinaryOperator::Add => op::F_ADD,
                    BinaryOperator::Subtract => op::F_SUB,
                    BinaryOperator::Multiply => op::F_MUL,
                    BinaryOperator::Divide => op::F_DIV,
                    other => return Err(format!("`{other:?}` on floats")),
                };
                Ok(Value::Id(self.emit_exact(
                    state,
                    opcode,
                    result,
                    &[left, right],
                )))
            }
            IrType::Integer(integer) => {
                let integer = *integer;
                let signed = integer.is_signed && integer != INDEX;
                // Величина сдвига может быть другого целого типа: к типу значения.
                if right_type != left_type {
                    right = self.emit(state, op::BITCAST, type_id, &[right]);
                }
                self.emit_integer(
                    state,
                    operator,
                    mode,
                    left,
                    right,
                    signed,
                    type_id,
                    result_type,
                )
            }
            other => Err(format!("arithmetic on `{other:?}` on the GPU")),
        }
    }

    /// Целая операция с режимом: проверка (ловушка), по модулю, с насыщением, `Option`.
    #[allow(clippy::too_many_arguments)]
    fn emit_integer(
        &mut self,
        state: &mut FunctionState,
        operator: BinaryOperator,
        mode: ArithmeticMode,
        left: u32,
        right: u32,
        signed: bool,
        type_id: u32,
        result_type: &IrType,
    ) -> Result<Value> {
        let bool_type = self.bool_type();
        let zero = self.constant_bits(type_id, 0);
        let maximum = self.constant_bits(type_id, if signed { 0x7FFF_FFFF } else { u32::MAX });
        let minimum = self.constant_bits(type_id, if signed { 0x8000_0000 } else { 0 });
        // Ответ по модулю 2³² и признак выхода за тип (у сложения, вычитания, умножения).
        let (wrapped, overflow) = match operator {
            BinaryOperator::Add | BinaryOperator::Subtract => {
                let add = operator == BinaryOperator::Add;
                if signed {
                    let opcode = if add { op::I_ADD } else { op::I_SUB };
                    let wrapped = self.emit(state, opcode, type_id, &[left, right]);
                    // Сложение: переполнение, если знаки слагаемых равны и отличаются от
                    // знака ответа; вычитание — если знаки разные, а у ответа знак правого.
                    let left_flip = self.emit(state, op::BITWISE_XOR, type_id, &[left, wrapped]);
                    let other = if add {
                        self.emit(state, op::BITWISE_XOR, type_id, &[right, wrapped])
                    } else {
                        self.emit(state, op::BITWISE_XOR, type_id, &[left, right])
                    };
                    let both = self.emit(state, op::BITWISE_AND, type_id, &[left_flip, other]);
                    let overflow = self.emit(state, op::S_LESS_THAN, bool_type, &[both, zero]);
                    (wrapped, Some(overflow))
                } else {
                    let pair = self.pair_type(type_id);
                    let opcode = if add {
                        op::I_ADD_CARRY
                    } else {
                        op::I_SUB_BORROW
                    };
                    let both = self.emit(state, opcode, pair, &[left, right]);
                    let wrapped = self.emit(state, op::COMPOSITE_EXTRACT, type_id, &[both, 0]);
                    let carry = self.emit(state, op::COMPOSITE_EXTRACT, type_id, &[both, 1]);
                    let overflow = self.emit(state, op::I_NOT_EQUAL, bool_type, &[carry, zero]);
                    (wrapped, Some(overflow))
                }
            }
            BinaryOperator::Multiply => {
                let pair = self.pair_type(type_id);
                let opcode = if signed {
                    op::S_MUL_EXTENDED
                } else {
                    op::U_MUL_EXTENDED
                };
                let both = self.emit(state, opcode, pair, &[left, right]);
                let wrapped = self.emit(state, op::COMPOSITE_EXTRACT, type_id, &[both, 0]);
                let high = self.emit(state, op::COMPOSITE_EXTRACT, type_id, &[both, 1]);
                let expected_high = if signed {
                    let thirty_one = self.constant_bits(type_id, 31);
                    self.emit(
                        state,
                        op::SHIFT_RIGHT_ARITHMETIC,
                        type_id,
                        &[wrapped, thirty_one],
                    )
                } else {
                    zero
                };
                let overflow = self.emit(state, op::I_NOT_EQUAL, bool_type, &[high, expected_high]);
                (wrapped, Some(overflow))
            }
            BinaryOperator::Divide | BinaryOperator::Remainder => {
                let is_zero = self.emit(state, op::I_EQUAL, bool_type, &[right, zero]);
                self.trap_if(state, is_zero, trap_codes::DIVISION_BY_ZERO);
                if signed {
                    // MIN / −1 не помещается; MIN % −1 = 0. Делится на 1, чтобы команда
                    // видеокарты не встретила этот случай вовсе.
                    let minus_one = self.constant_bits(type_id, u32::MAX);
                    let one = self.constant_bits(type_id, 1);
                    let is_minimum = self.emit(state, op::I_EQUAL, bool_type, &[left, minimum]);
                    let is_minus_one =
                        self.emit(state, op::I_EQUAL, bool_type, &[right, minus_one]);
                    let special = self.emit(
                        state,
                        op::LOGICAL_AND,
                        bool_type,
                        &[is_minimum, is_minus_one],
                    );
                    let safe_right = self.emit(state, op::SELECT, type_id, &[special, one, right]);
                    if operator == BinaryOperator::Divide {
                        let quotient = self.emit(state, op::S_DIV, type_id, &[left, safe_right]);
                        (quotient, Some(special))
                    } else {
                        let remainder = self.emit(state, op::S_REM, type_id, &[left, safe_right]);
                        let remainder =
                            self.emit(state, op::SELECT, type_id, &[special, zero, remainder]);
                        (remainder, None)
                    }
                } else {
                    let opcode = if operator == BinaryOperator::Divide {
                        op::U_DIV
                    } else {
                        op::U_MOD
                    };
                    (self.emit(state, opcode, type_id, &[left, right]), None)
                }
            }
            BinaryOperator::BitwiseAnd | BinaryOperator::BitwiseOr | BinaryOperator::BitwiseXor => {
                let opcode = match operator {
                    BinaryOperator::BitwiseAnd => op::BITWISE_AND,
                    BinaryOperator::BitwiseOr => op::BITWISE_OR,
                    _ => op::BITWISE_XOR,
                };
                (self.emit(state, opcode, type_id, &[left, right]), None)
            }
            BinaryOperator::ShiftLeft | BinaryOperator::ShiftRight => {
                // Величина сдвига — от 0 до 31 (отрицательная у знакового — тоже ошибка).
                let thirty_two = self.constant_bits(type_id, 32);
                let too_large = self.emit(
                    state,
                    op::U_GREATER_THAN_EQUAL,
                    bool_type,
                    &[right, thirty_two],
                );
                self.trap_if(state, too_large, trap_codes::SHIFT_TOO_LARGE);
                let opcode = match (operator, signed) {
                    (BinaryOperator::ShiftLeft, _) => op::SHIFT_LEFT_LOGICAL,
                    (_, true) => op::SHIFT_RIGHT_ARITHMETIC,
                    (_, false) => op::SHIFT_RIGHT_LOGICAL,
                };
                (self.emit(state, opcode, type_id, &[left, right]), None)
            }
        };
        let Some(overflow) = overflow else {
            return Ok(Value::Id(wrapped));
        };
        Ok(Value::Id(match mode {
            ArithmeticMode::Checked => {
                self.trap_if(state, overflow, trap_codes::OVERFLOW);
                wrapped
            }
            ArithmeticMode::Wrapping => wrapped,
            ArithmeticMode::Saturating => {
                // Граница — по знаку точного ответа.
                let bound = match (operator, signed) {
                    (BinaryOperator::Add, true) => {
                        let negative = self.emit(state, op::S_LESS_THAN, bool_type, &[left, zero]);
                        self.emit(state, op::SELECT, type_id, &[negative, minimum, maximum])
                    }
                    (BinaryOperator::Subtract, true) => {
                        let negative = self.emit(state, op::S_LESS_THAN, bool_type, &[left, zero]);
                        self.emit(state, op::SELECT, type_id, &[negative, minimum, maximum])
                    }
                    (BinaryOperator::Multiply, true) => {
                        let signs = self.emit(state, op::BITWISE_XOR, type_id, &[left, right]);
                        let negative = self.emit(state, op::S_LESS_THAN, bool_type, &[signs, zero]);
                        self.emit(state, op::SELECT, type_id, &[negative, minimum, maximum])
                    }
                    (BinaryOperator::Subtract, false) => minimum,
                    (BinaryOperator::Divide, true) => maximum,
                    _ => maximum,
                };
                self.emit(state, op::SELECT, type_id, &[overflow, bound, wrapped])
            }
            ArithmeticMode::Optional(layout) => {
                // `Option`: `None` при выходе за тип, иначе `Some(ответ)`.
                let IrType::Enum(option) = result_type else {
                    return Err("`AddChecked` without an `Option`".to_string());
                };
                let _ = layout;
                self.make_option(state, *option, overflow, wrapped)?
            }
        }))
    }

    /// `{ uint, uint }` или `{ int, int }`: ответ команд с переносом.
    fn pair_type(&mut self, type_id: u32) -> u32 {
        let key = TypeKey::Function {
            result: u32::MAX,
            parameters: vec![type_id, type_id],
        };
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.new_id();
        instruction(&mut self.globals, op::TYPE_STRUCT, &[id, type_id, type_id]);
        self.types.insert(key, id);
        id
    }

    /// Значение `Option` с раскладкой `option`: `None`, если `is_none`, иначе `Some(value)`.
    fn make_option(
        &mut self,
        state: &mut FunctionState,
        option: EnumId,
        is_none: u32,
        value: u32,
    ) -> Result<u32> {
        let variants = self.module.enums[option.0].variants.clone();
        let some = variants
            .iter()
            .position(|variant| variant.name == "Some")
            .ok_or("an `Option` without `Some`")?;
        let none = variants
            .iter()
            .position(|variant| variant.name == "None")
            .ok_or("an `Option` without `None`")?;
        let type_id = self.enum_type(option)?;
        let some_tag = self.uint_constant(some as u32);
        let none_tag = self.uint_constant(none as u32);
        let uint = self.uint_type();
        let tag = self.emit(state, op::SELECT, uint, &[is_none, none_tag, some_tag]);
        let mut members = vec![tag];
        for (index, variant) in variants.iter().enumerate() {
            for field_type in &variant.payload {
                if index == some {
                    members.push(value);
                } else {
                    let field_type = self.ir_type(field_type)?;
                    members.push(self.undefined(field_type));
                }
            }
        }
        Ok(self.emit(state, op::COMPOSITE_CONSTRUCT, type_id, &members))
    }

    fn emit_convert(
        &mut self,
        state: &mut FunctionState,
        value: ValueId,
        mode: ConversionMode,
        result_type: &IrType,
    ) -> Result<Value> {
        let source_type = state.function.value_type(value).clone();
        let value = self.id(state, value)?;
        if mode == ConversionMode::Bits {
            let target = self.ir_type(result_type)?;
            return Ok(Value::Id(self.emit(state, op::BITCAST, target, &[value])));
        }
        let bool_type = self.bool_type();
        // `index` на видеокарте — `uint32`.
        let as_gpu = |value_type: &IrType| match value_type {
            IrType::Integer(integer) if *integer == INDEX => IrType::Integer(IntegerType {
                bits: 32,
                is_signed: false,
            }),
            other => other.clone(),
        };
        let source = as_gpu(&source_type);
        let target_ir = match &mode {
            ConversionMode::Checked(option) => self.module.enums[option.0]
                .variants
                .iter()
                .find(|variant| variant.name == "Some")
                .and_then(|variant| variant.payload.first().cloned())
                .unwrap_or(IrType::Unit),
            _ => result_type.clone(),
        };
        let target_gpu = as_gpu(&target_ir);
        let target_id = self.ir_type(&target_ir)?;
        // Само преобразование (без проверки диапазона) и признак «не помещается».
        let (converted, doesnt_fit) = match (&source, &target_gpu) {
            (IrType::Integer(from), IrType::Integer(to)) => {
                let converted = if from == to {
                    value
                } else {
                    self.emit(state, op::BITCAST, target_id, &[value])
                };
                // Знаковое → беззнаковое: отрицательное не помещается; наоборот — больше
                // 2³¹ − 1.
                let doesnt_fit = if from.is_signed && !to.is_signed {
                    let source_id = self.ir_type(&source)?;
                    let zero = self.constant_bits(source_id, 0);
                    Some(self.emit(state, op::S_LESS_THAN, bool_type, &[value, zero]))
                } else if !from.is_signed && to.is_signed {
                    let source_id = self.ir_type(&source)?;
                    let limit = self.constant_bits(source_id, 0x7FFF_FFFF);
                    Some(self.emit(state, op::U_GREATER_THAN, bool_type, &[value, limit]))
                } else {
                    None
                };
                (converted, doesnt_fit)
            }
            (IrType::Integer(from), IrType::Float32) => {
                let opcode = if from.is_signed {
                    op::CONVERT_S_TO_F
                } else {
                    op::CONVERT_U_TO_F
                };
                let converted = self.emit(state, opcode, target_id, &[value]);
                // Точно ли: обратно в целое — то же число (и не за пределом диапазона).
                let doesnt_fit = if matches!(mode, ConversionMode::Checked(_)) {
                    let source_id = self.ir_type(&source)?;
                    let back_opcode = if from.is_signed {
                        op::CONVERT_F_TO_S
                    } else {
                        op::CONVERT_F_TO_U
                    };
                    let limit_bits = if from.is_signed {
                        0x4F00_0000
                    } else {
                        0x4F80_0000
                    };
                    let float = self.ir_type(&IrType::Float32)?;
                    let limit = self.constant_bits(float, limit_bits);
                    let too_large = self.emit(
                        state,
                        op::F_ORD_GREATER_THAN_EQUAL,
                        bool_type,
                        &[converted, limit],
                    );
                    let back = self.emit(state, back_opcode, source_id, &[converted]);
                    let different = self.emit(state, op::I_NOT_EQUAL, bool_type, &[back, value]);
                    Some(self.emit(state, op::LOGICAL_OR, bool_type, &[too_large, different]))
                } else {
                    None
                };
                (converted, doesnt_fit)
            }
            (IrType::Float32, IrType::Integer(to)) => {
                // Дробная часть отбрасывается; NaN, бесконечность и большие числа не
                // помещаются (как `convert_number`).
                let float = self.ir_type(&IrType::Float32)?;
                let truncated = self.glsl_call(state, float, glsl::TRUNC, &[value]);
                let (low, high) = if to.is_signed {
                    (0xCF00_0000u32, 0x4F00_0000u32)
                } else {
                    (0x0000_0000u32, 0x4F80_0000u32)
                };
                let low = self.constant_bits(float, low);
                let high = self.constant_bits(float, high);
                let above_low = self.emit(
                    state,
                    op::F_ORD_GREATER_THAN_EQUAL,
                    bool_type,
                    &[truncated, low],
                );
                let below_high =
                    self.emit(state, op::F_ORD_LESS_THAN, bool_type, &[truncated, high]);
                let fits = self.emit(state, op::LOGICAL_AND, bool_type, &[above_low, below_high]);
                let doesnt_fit = self.emit(state, op::LOGICAL_NOT, bool_type, &[fits]);
                // Вне диапазона команда видеокарты не определена: подставляется 0.
                let zero = self.constant_bits(float, 0);
                let safe = self.emit(state, op::SELECT, float, &[fits, truncated, zero]);
                let opcode = if to.is_signed {
                    op::CONVERT_F_TO_S
                } else {
                    op::CONVERT_F_TO_U
                };
                (
                    self.emit(state, opcode, target_id, &[safe]),
                    Some(doesnt_fit),
                )
            }
            (IrType::Float32, IrType::Float32) => (value, None),
            (from, to) => {
                return Err(format!("converting `{from:?}` to `{to:?}` on the GPU"));
            }
        };
        Ok(Value::Id(match mode {
            ConversionMode::Checked(option) => match doesnt_fit {
                Some(doesnt_fit) => self.make_option(state, option, doesnt_fit, converted)?,
                None => {
                    let false_value = self.bool_constant(false);
                    self.make_option(state, option, false_value, converted)?
                }
            },
            _ => converted,
        }))
    }

    fn glsl_call(
        &mut self,
        state: &mut FunctionState,
        type_id: u32,
        function: u32,
        arguments: &[u32],
    ) -> u32 {
        let mut operands = vec![self.glsl, function];
        operands.extend_from_slice(arguments);
        self.emit(state, op::EXT_INST, type_id, &operands)
    }

    fn emit_math(
        &mut self,
        state: &mut FunctionState,
        function: MathFunction,
        arguments: &[ValueId],
        result_type: &IrType,
    ) -> Result<Value> {
        let argument_type = state.function.value_type(arguments[0]).clone();
        let mut values = Vec::new();
        for argument in arguments {
            values.push(self.id(state, *argument)?);
        }
        let type_id = self.ir_type(result_type)?;
        let simple = |function: MathFunction| match function {
            MathFunction::SquareRoot => Some(glsl::SQRT),
            MathFunction::Absolute => Some(glsl::F_ABS),
            MathFunction::Floor => Some(glsl::FLOOR),
            MathFunction::Ceiling => Some(glsl::CEIL),
            MathFunction::Round => Some(glsl::ROUND_EVEN),
            MathFunction::Truncate => Some(glsl::TRUNC),
            _ => None,
        };
        if let Some(glsl_function) = simple(function) {
            return Ok(Value::Id(self.glsl_call(
                state,
                type_id,
                glsl_function,
                &values,
            )));
        }
        match function {
            MathFunction::Dot => {
                // ((x·x′ + y·y′) + z·z′) + w·w′ — порядок как на процессоре.
                let IrType::Vector(lanes) = argument_type else {
                    return Err("`Dot` of a non-vector".to_string());
                };
                let float = self.ir_type(&IrType::Float32)?;
                let mut sum: Option<u32> = None;
                for lane in 0..u32::from(lanes) {
                    let left = self.emit(state, op::COMPOSITE_EXTRACT, float, &[values[0], lane]);
                    let right = self.emit(state, op::COMPOSITE_EXTRACT, float, &[values[1], lane]);
                    let product = self.emit_exact(state, op::F_MUL, float, &[left, right]);
                    sum = Some(match sum {
                        None => product,
                        Some(previous) => {
                            self.emit_exact(state, op::F_ADD, float, &[previous, product])
                        }
                    });
                }
                Ok(Value::Id(
                    sum.unwrap_or_else(|| self.constant_bits(float, 0)),
                ))
            }
            MathFunction::CountOnes | MathFunction::LeadingZeros | MathFunction::TrailingZeros => {
                if !matches!(argument_type, IrType::Integer(integer) if integer.bits == 32) {
                    return Err(format!(
                        "`{}` of integers other than 32-bit ones on the GPU",
                        function.name()
                    ));
                }
                let value = values[0];
                Ok(Value::Id(match function {
                    MathFunction::CountOnes => self.emit(state, op::BIT_COUNT, type_id, &[value]),
                    // 31 − номер старшей единицы; у нуля номер −1, и выходит 32.
                    MathFunction::LeadingZeros => {
                        let highest = self.glsl_call(state, type_id, glsl::FIND_U_MSB, &[value]);
                        let thirty_one = self.constant_bits(type_id, 31);
                        self.emit(state, op::I_SUB, type_id, &[thirty_one, highest])
                    }
                    // Номер младшей единицы; у нуля — 32.
                    _ => {
                        let lowest = self.glsl_call(state, type_id, glsl::FIND_I_LSB, &[value]);
                        let zero = self.constant_bits(type_id, 0);
                        let width = self.constant_bits(type_id, 32);
                        let bool_type = self.bool_type();
                        let is_zero = self.emit(state, op::I_EQUAL, bool_type, &[value, zero]);
                        self.emit(state, op::SELECT, type_id, &[is_zero, width, lowest])
                    }
                }))
            }
            MathFunction::Minimum | MathFunction::Maximum
                if let IrType::Integer(integer) = &argument_type =>
            {
                // Целые: сравнение и выбор (`OpSelect`), со знаком или без.
                let less = if integer.is_signed {
                    op::S_LESS_THAN
                } else {
                    op::U_LESS_THAN
                };
                let bool_type = self.bool_type();
                let first_is_less = self.emit(state, less, bool_type, &[values[0], values[1]]);
                let (when_less, otherwise) = if function == MathFunction::Minimum {
                    (values[0], values[1])
                } else {
                    (values[1], values[0])
                };
                Ok(Value::Id(self.emit(
                    state,
                    op::SELECT,
                    type_id,
                    &[first_is_less, when_less, otherwise],
                )))
            }
            MathFunction::Minimum | MathFunction::Maximum => {
                // Как на процессоре: NaN, если одно из чисел NaN; `-0.0 < 0.0`.
                let lanes = match argument_type {
                    IrType::Vector(lanes) => u32::from(lanes),
                    _ => 1,
                };
                let is_minimum = function == MathFunction::Minimum;
                if lanes == 1 {
                    return Ok(Value::Id(
                        self.exact_extreme(state, values[0], values[1], is_minimum),
                    ));
                }
                let float = self.ir_type(&IrType::Float32)?;
                let mut parts = Vec::new();
                for lane in 0..lanes {
                    let left = self.emit(state, op::COMPOSITE_EXTRACT, float, &[values[0], lane]);
                    let right = self.emit(state, op::COMPOSITE_EXTRACT, float, &[values[1], lane]);
                    parts.push(self.exact_extreme(state, left, right, is_minimum));
                }
                Ok(Value::Id(self.emit(
                    state,
                    op::COMPOSITE_CONSTRUCT,
                    type_id,
                    &parts,
                )))
            }
            _ => Err(format!("`{function:?}` on the GPU")),
        }
    }

    /// Остаток дробных `left % right` — точный, как `fmod` процессора (знак — у делимого).
    /// `OpFRem` видеокарты неточен и теряет знак нуля, поэтому — своя функция; у векторов —
    /// по каждому месту.
    fn emit_float_remainder(
        &mut self,
        state: &mut FunctionState,
        left: u32,
        right: u32,
        result_type: &IrType,
    ) -> Result<u32> {
        let function = self.remainder_function();
        let float = self.type_id(TypeKey::Float);
        match result_type {
            IrType::Vector(lanes) => {
                let vector = self.ir_type(result_type)?;
                let mut parts = Vec::new();
                for lane in 0..u32::from(*lanes) {
                    let x = self.emit(state, op::COMPOSITE_EXTRACT, float, &[left, lane]);
                    let y = self.emit(state, op::COMPOSITE_EXTRACT, float, &[right, lane]);
                    parts.push(self.emit(state, op::FUNCTION_CALL, float, &[function, x, y]));
                }
                Ok(self.emit(state, op::COMPOSITE_CONSTRUCT, vector, &parts))
            }
            _ => Ok(self.emit(state, op::FUNCTION_CALL, float, &[function, left, right])),
        }
    }

    /// Функция SPIR-V `float32 remainder(float32 x, float32 y)` (строится один раз).
    ///
    /// Алгоритм `fmod` над битами (как в musl): мантиссы — целые с явной единицей, `x`
    /// уменьшается вычитанием `y`, сдвинутого на разницу порядков, — по одному порядку за
    /// шаг цикла (не больше 277 шагов); затем нормализация. Всё в целых командах: ответ
    /// точный, `±0`, NaN и бесконечности — по IEEE 754.
    fn remainder_function(&mut self) -> u32 {
        if let Some(function) = self.remainder {
            return function;
        }
        let float = self.type_id(TypeKey::Float);
        let uint = self.uint_type();
        let int = self.type_id(TypeKey::Int { signed: true });
        let boolean = self.bool_type();
        let function_type = self.type_id(TypeKey::Function {
            result: float,
            parameters: vec![float, float],
        });
        let uint_pointer = self.pointer_type(storage::FUNCTION, uint);
        let int_pointer = self.pointer_type(storage::FUNCTION, int);
        let constant =
            |generator: &mut Self, type_id: u32, bits: u32| generator.constant_bits(type_id, bits);
        let sign_bit = constant(self, uint, 0x8000_0000);
        let magnitude_mask = constant(self, uint, 0x7FFF_FFFF);
        let mantissa_mask = constant(self, uint, 0x007F_FFFF);
        let hidden_bit = constant(self, uint, 0x0080_0000);
        let infinity = constant(self, uint, 0x7F80_0000);
        let quiet_nan = constant(self, uint, 0x7FC0_0000);
        let uint_zero = constant(self, uint, 0);
        let uint_one = constant(self, uint, 1);
        let twenty_three_uint = constant(self, uint, 23);
        let all_exponent = constant(self, uint, 255);
        let int_zero = constant(self, int, 0);
        let int_one = constant(self, int, 1);
        let int_twenty_three = constant(self, int, 23);
        let int_thirty_one = constant(self, int, 31);
        let glsl = self.glsl;

        let function = self.new_id();
        self.remainder = Some(function);
        let x = self.new_id();
        let y = self.new_id();
        let entry = self.new_id();
        let header = self.new_id();
        let body = self.new_id();
        let continuing = self.new_id();
        let merge = self.new_id();
        let mantissa_variable = self.new_id();
        let exponent_variable = self.new_id();
        self.name(function, "flick.remainder.float32");

        let mut words = Vec::new();
        instruction(
            &mut words,
            op::FUNCTION,
            &[float, function, 0, function_type],
        );
        instruction(&mut words, op::FUNCTION_PARAMETER, &[float, x]);
        instruction(&mut words, op::FUNCTION_PARAMETER, &[float, y]);
        instruction(&mut words, op::LABEL, &[entry]);
        instruction(
            &mut words,
            op::VARIABLE,
            &[uint_pointer, mantissa_variable, storage::FUNCTION],
        );
        instruction(
            &mut words,
            op::VARIABLE,
            &[int_pointer, exponent_variable, storage::FUNCTION],
        );
        // Одна команда с результатом: новый ид, команда в `words`.
        let emit =
            |generator: &mut Self, words: &mut Vec<u32>, opcode, type_id, operands: &[u32]| {
                let id = generator.new_id();
                let mut all = vec![type_id, id];
                all.extend_from_slice(operands);
                instruction(words, opcode, &all);
                id
            };
        let x_bits = emit(self, &mut words, op::BITCAST, uint, &[x]);
        let y_bits = emit(self, &mut words, op::BITCAST, uint, &[y]);
        let sign = emit(self, &mut words, op::BITWISE_AND, uint, &[x_bits, sign_bit]);
        let x_magnitude = emit(
            self,
            &mut words,
            op::BITWISE_AND,
            uint,
            &[x_bits, magnitude_mask],
        );
        let y_magnitude = emit(
            self,
            &mut words,
            op::BITWISE_AND,
            uint,
            &[y_bits, magnitude_mask],
        );
        // Особые случаи: `y` — ноль или NaN, `x` — бесконечность или NaN → NaN; `|x| < |y|`
        // → `x`; `|x| = |y|` → ноль со знаком `x`.
        let y_zero = emit(
            self,
            &mut words,
            op::I_EQUAL,
            boolean,
            &[y_magnitude, uint_zero],
        );
        let y_nan = emit(
            self,
            &mut words,
            op::U_GREATER_THAN,
            boolean,
            &[y_magnitude, infinity],
        );
        let x_exponent_raw = emit(
            self,
            &mut words,
            op::SHIFT_RIGHT_LOGICAL,
            uint,
            &[x_magnitude, twenty_three_uint],
        );
        let y_exponent_raw = emit(
            self,
            &mut words,
            op::SHIFT_RIGHT_LOGICAL,
            uint,
            &[y_magnitude, twenty_three_uint],
        );
        let x_not_finite = emit(
            self,
            &mut words,
            op::I_EQUAL,
            boolean,
            &[x_exponent_raw, all_exponent],
        );
        let gives_nan = emit(self, &mut words, op::LOGICAL_OR, boolean, &[y_zero, y_nan]);
        let gives_nan = emit(
            self,
            &mut words,
            op::LOGICAL_OR,
            boolean,
            &[gives_nan, x_not_finite],
        );
        let gives_x = emit(
            self,
            &mut words,
            op::U_LESS_THAN,
            boolean,
            &[x_magnitude, y_magnitude],
        );
        let gives_zero = emit(
            self,
            &mut words,
            op::I_EQUAL,
            boolean,
            &[x_magnitude, y_magnitude],
        );

        // Мантисса с явной единицей и порядок; у субнормальных — сдвиг к старшему биту.
        let normalize =
            |generator: &mut Self, words: &mut Vec<u32>, magnitude: u32, exponent_raw: u32| {
                let mantissa = emit(
                    generator,
                    words,
                    op::BITWISE_AND,
                    uint,
                    &[magnitude, mantissa_mask],
                );
                let is_subnormal = emit(
                    generator,
                    words,
                    op::I_EQUAL,
                    boolean,
                    &[exponent_raw, uint_zero],
                );
                let highest = emit(
                    generator,
                    words,
                    op::EXT_INST,
                    int,
                    &[glsl, glsl::FIND_U_MSB, mantissa],
                );
                let shift = emit(
                    generator,
                    words,
                    op::I_SUB,
                    int,
                    &[int_twenty_three, highest],
                );
                let shifted = emit(
                    generator,
                    words,
                    op::SHIFT_LEFT_LOGICAL,
                    uint,
                    &[mantissa, shift],
                );
                let subnormal_exponent = emit(generator, words, op::I_SUB, int, &[int_one, shift]);
                let with_hidden = emit(
                    generator,
                    words,
                    op::BITWISE_OR,
                    uint,
                    &[mantissa, hidden_bit],
                );
                let exponent = emit(generator, words, op::BITCAST, int, &[exponent_raw]);
                let mantissa = emit(
                    generator,
                    words,
                    op::SELECT,
                    uint,
                    &[is_subnormal, shifted, with_hidden],
                );
                let exponent = emit(
                    generator,
                    words,
                    op::SELECT,
                    int,
                    &[is_subnormal, subnormal_exponent, exponent],
                );
                (mantissa, exponent)
            };
        let (x_mantissa, x_exponent) = normalize(self, &mut words, x_magnitude, x_exponent_raw);
        let (y_mantissa, y_exponent) = normalize(self, &mut words, y_magnitude, y_exponent_raw);
        instruction(&mut words, op::STORE, &[mantissa_variable, x_mantissa]);
        instruction(&mut words, op::STORE, &[exponent_variable, x_exponent]);
        instruction(&mut words, op::BRANCH, &[header]);

        // Цикл: пока порядок `x` больше порядка `y` — вычесть `y`, если можно, и сдвинуть.
        instruction(&mut words, op::LABEL, &[header]);
        let exponent = emit(self, &mut words, op::LOAD, int, &[exponent_variable]);
        let more = emit(
            self,
            &mut words,
            op::S_GREATER_THAN,
            boolean,
            &[exponent, y_exponent],
        );
        instruction(&mut words, op::LOOP_MERGE, &[merge, continuing, 0]);
        instruction(&mut words, op::BRANCH_CONDITIONAL, &[more, body, merge]);
        instruction(&mut words, op::LABEL, &[body]);
        let mantissa = emit(self, &mut words, op::LOAD, uint, &[mantissa_variable]);
        let difference = emit(self, &mut words, op::I_SUB, uint, &[mantissa, y_mantissa]);
        let signed_difference = emit(self, &mut words, op::BITCAST, int, &[difference]);
        let fits = emit(
            self,
            &mut words,
            op::S_GREATER_THAN_EQUAL,
            boolean,
            &[signed_difference, int_zero],
        );
        let reduced = emit(
            self,
            &mut words,
            op::SELECT,
            uint,
            &[fits, difference, mantissa],
        );
        let doubled = emit(
            self,
            &mut words,
            op::SHIFT_LEFT_LOGICAL,
            uint,
            &[reduced, uint_one],
        );
        instruction(&mut words, op::STORE, &[mantissa_variable, doubled]);
        let lower = emit(self, &mut words, op::I_SUB, int, &[exponent, int_one]);
        instruction(&mut words, op::STORE, &[exponent_variable, lower]);
        instruction(&mut words, op::BRANCH, &[continuing]);
        instruction(&mut words, op::LABEL, &[continuing]);
        instruction(&mut words, op::BRANCH, &[header]);

        // После цикла: последнее вычитание, нормализация, сборка числа.
        instruction(&mut words, op::LABEL, &[merge]);
        let mantissa = emit(self, &mut words, op::LOAD, uint, &[mantissa_variable]);
        let exponent = emit(self, &mut words, op::LOAD, int, &[exponent_variable]);
        let difference = emit(self, &mut words, op::I_SUB, uint, &[mantissa, y_mantissa]);
        let signed_difference = emit(self, &mut words, op::BITCAST, int, &[difference]);
        let fits = emit(
            self,
            &mut words,
            op::S_GREATER_THAN_EQUAL,
            boolean,
            &[signed_difference, int_zero],
        );
        let mantissa = emit(
            self,
            &mut words,
            op::SELECT,
            uint,
            &[fits, difference, mantissa],
        );
        let exact_zero = emit(
            self,
            &mut words,
            op::I_EQUAL,
            boolean,
            &[mantissa, uint_zero],
        );
        let highest = emit(
            self,
            &mut words,
            op::EXT_INST,
            int,
            &[glsl, glsl::FIND_U_MSB, mantissa],
        );
        let shift = emit(
            self,
            &mut words,
            op::I_SUB,
            int,
            &[int_twenty_three, highest],
        );
        // В особых случаях (`y` — ноль) мантисса не нормальна: сдвиг — не меньше нуля, чтобы
        // команда оставалась определённой (ответ всё равно заменяется).
        let negative = emit(
            self,
            &mut words,
            op::S_LESS_THAN,
            boolean,
            &[shift, int_zero],
        );
        let shift = emit(
            self,
            &mut words,
            op::SELECT,
            int,
            &[negative, int_zero, shift],
        );
        let mantissa = emit(
            self,
            &mut words,
            op::SHIFT_LEFT_LOGICAL,
            uint,
            &[mantissa, shift],
        );
        let exponent = emit(self, &mut words, op::I_SUB, int, &[exponent, shift]);
        // Нормальное: порядок в биты 23…30; субнормальное: сдвиг вправо на `1 − порядок`.
        let normal = emit(
            self,
            &mut words,
            op::S_GREATER_THAN,
            boolean,
            &[exponent, int_zero],
        );
        let without_hidden = emit(self, &mut words, op::I_SUB, uint, &[mantissa, hidden_bit]);
        let exponent_bits = emit(
            self,
            &mut words,
            op::SHIFT_LEFT_LOGICAL,
            int,
            &[exponent, int_twenty_three],
        );
        let exponent_bits = emit(self, &mut words, op::BITCAST, uint, &[exponent_bits]);
        let normal_bits = emit(
            self,
            &mut words,
            op::BITWISE_OR,
            uint,
            &[without_hidden, exponent_bits],
        );
        let right_shift = emit(self, &mut words, op::I_SUB, int, &[int_one, exponent]);
        // Сдвиг вправо — от 0 до 31 (точный ответ так далеко не уходит; у нормального числа
        // значение не используется).
        let too_far = emit(
            self,
            &mut words,
            op::S_GREATER_THAN,
            boolean,
            &[right_shift, int_thirty_one],
        );
        let right_shift = emit(
            self,
            &mut words,
            op::SELECT,
            int,
            &[too_far, int_thirty_one, right_shift],
        );
        let below = emit(
            self,
            &mut words,
            op::S_LESS_THAN,
            boolean,
            &[right_shift, int_zero],
        );
        let right_shift = emit(
            self,
            &mut words,
            op::SELECT,
            int,
            &[below, int_zero, right_shift],
        );
        let subnormal_bits = emit(
            self,
            &mut words,
            op::SHIFT_RIGHT_LOGICAL,
            uint,
            &[mantissa, right_shift],
        );
        let bits = emit(
            self,
            &mut words,
            op::SELECT,
            uint,
            &[normal, normal_bits, subnormal_bits],
        );
        let bits = emit(self, &mut words, op::BITWISE_OR, uint, &[bits, sign]);
        // Особые случаи — поверх (в обратном порядке старшинства).
        let bits = emit(
            self,
            &mut words,
            op::SELECT,
            uint,
            &[exact_zero, sign, bits],
        );
        let bits = emit(
            self,
            &mut words,
            op::SELECT,
            uint,
            &[gives_zero, sign, bits],
        );
        let bits = emit(self, &mut words, op::SELECT, uint, &[gives_x, x_bits, bits]);
        let bits = emit(
            self,
            &mut words,
            op::SELECT,
            uint,
            &[gives_nan, quiet_nan, bits],
        );
        let result = emit(self, &mut words, op::BITCAST, float, &[bits]);
        instruction(&mut words, op::RETURN_VALUE, &[result]);
        instruction(&mut words, op::FUNCTION_END, &[]);
        self.functions.extend(words);
        function
    }

    /// Меньшее (или большее) из двух `float32` по правилам процессора Flick.
    fn exact_extreme(
        &mut self,
        state: &mut FunctionState,
        left: u32,
        right: u32,
        is_minimum: bool,
    ) -> u32 {
        // Всё — в целых числах над битами: драйвер вправе не различать `±0` и выбрасывать
        // проверки NaN в дробных командах (Vulkan 1.1 без `SignedZeroInfNanPreserve`), а в
        // целых он ничего не меняет.
        let float = self.type_id(TypeKey::Float);
        let int = self.type_id(TypeKey::Int { signed: true });
        let uint = self.uint_type();
        let bool_type = self.bool_type();
        let magnitude_mask = self.constant_bits(uint, 0x7FFF_FFFF);
        let infinity = self.constant_bits(uint, 0x7F80_0000);
        let thirty_one = self.uint_constant(31);
        let mut bits = Vec::new();
        let mut keys = Vec::new();
        let mut nans = Vec::new();
        for value in [left, right] {
            let raw = self.emit(state, op::BITCAST, uint, &[value]);
            // NaN: модуль битов больше битов бесконечности.
            let magnitude = self.emit(state, op::BITWISE_AND, uint, &[raw, magnitude_mask]);
            nans.push(self.emit(state, op::U_GREATER_THAN, bool_type, &[magnitude, infinity]));
            // Ключ порядка: у отрицательных биты модуля переворачиваются, тогда сравнение
            // целых со знаком совпадает с порядком дробных, и `-0` (ключ −1) меньше `+0` (0).
            let signed = self.emit(state, op::BITCAST, int, &[raw]);
            let sign = self.emit(
                state,
                op::SHIFT_RIGHT_ARITHMETIC,
                int,
                &[signed, thirty_one],
            );
            let sign = self.emit(state, op::BITCAST, uint, &[sign]);
            let flip = self.emit(state, op::BITWISE_AND, uint, &[sign, magnitude_mask]);
            let key = self.emit(state, op::BITWISE_XOR, uint, &[raw, flip]);
            keys.push(self.emit(state, op::BITCAST, int, &[key]));
            bits.push(raw);
        }
        let any_nan = self.emit(state, op::LOGICAL_OR, bool_type, &[nans[0], nans[1]]);
        let compare = if is_minimum {
            op::S_LESS_THAN
        } else {
            op::S_GREATER_THAN
        };
        let left_wins = self.emit(state, compare, bool_type, &[keys[0], keys[1]]);
        let chosen = self.emit(state, op::SELECT, uint, &[left_wins, bits[0], bits[1]]);
        let nan = self.constant_bits(uint, 0x7FC0_0000);
        let result = self.emit(state, op::SELECT, uint, &[any_nan, nan, chosen]);
        self.emit(state, op::BITCAST, float, &[result])
    }

    fn emit_call(
        &mut self,
        state: &mut FunctionState,
        function: FunctionId,
        arguments: &[ValueId],
        result_type: &IrType,
    ) -> Result<Value> {
        let callee_name = self.module.functions[function.0].name.as_str();
        if texture_functions::operation(callee_name).is_some() {
            return self.emit_texture_call(state, callee_name, arguments);
        }
        let callee = self.function_id(function);
        let result = self.ir_type(result_type)?;
        // `exclusive`-аргумент — копия во временной переменной (так требует логическая
        // адресация SPIR-V); после вызова она переписывается обратно.
        let mut operands = vec![callee];
        let mut write_back = Vec::new();
        for argument in arguments {
            match self.value(state, *argument)? {
                Value::Pointer { id, .. } => {
                    let IrType::Pointer(pointee) = state.function.value_type(*argument).clone()
                    else {
                        return Err("a pointer argument of unknown type".to_string());
                    };
                    let pointee = self.ir_type(&pointee)?;
                    let pointer_type = self.pointer_type(storage::FUNCTION, pointee);
                    let temporary = self.new_id();
                    instruction(
                        &mut state.variables,
                        op::VARIABLE,
                        &[pointer_type, temporary, storage::FUNCTION],
                    );
                    let current = self.emit(state, op::LOAD, pointee, &[id]);
                    instruction(&mut state.words, op::STORE, &[temporary, current]);
                    operands.push(temporary);
                    write_back.push((temporary, id, pointee));
                }
                Value::Id(id) => operands.push(id),
                other => {
                    return Err(format!(
                        "`{}`: {other:?} cannot be passed to a function on the GPU",
                        state.function.name
                    ));
                }
            }
        }
        let returned = self.new_id();
        let mut words = vec![result, returned];
        words.extend(&operands);
        instruction(&mut state.words, op::FUNCTION_CALL, &words);
        for (temporary, original, pointee) in write_back {
            let value = self.emit(state, op::LOAD, pointee, &[temporary]);
            instruction(&mut state.words, op::STORE, &[original, value]);
        }
        // Ловушка в вызванной функции — выход и отсюда.
        let bool_type = self.bool_type();
        let trapped = self.emit(state, op::LOAD, bool_type, &[self.trapped]);
        let leave = self.new_id();
        let continue_label = self.new_id();
        instruction(&mut state.words, op::SELECTION_MERGE, &[continue_label, 0]);
        instruction(
            &mut state.words,
            op::BRANCH_CONDITIONAL,
            &[trapped, leave, continue_label],
        );
        self.start_label(state, leave);
        self.emit_leave(state);
        self.start_label(state, continue_label);
        Ok(if *result_type == IrType::Unit {
            Value::Unit
        } else {
            Value::Id(returned)
        })
    }

    fn emit_terminator(
        &mut self,
        state: &mut FunctionState,
        block: BlockId,
        terminator: &Terminator,
    ) -> Result<()> {
        let construct = state.constructs.get(&block).copied();
        match terminator {
            Terminator::Jump { target, arguments } => {
                let mut values = Vec::new();
                for argument in arguments {
                    values.push(self.id(state, *argument)?);
                }
                state.incoming[target.0].push((values, state.label));
                if let Some(Construct::Loop {
                    merge,
                    continue_target,
                }) = construct
                {
                    instruction(
                        &mut state.words,
                        op::LOOP_MERGE,
                        &[state.labels[merge.0], state.labels[continue_target.0], 0],
                    );
                }
                instruction(&mut state.words, op::BRANCH, &[state.labels[target.0]]);
            }
            Terminator::Branch {
                condition,
                if_true,
                if_false,
            } => {
                let condition = self.id(state, *condition)?;
                state.incoming[if_true.0].push((Vec::new(), state.label));
                state.incoming[if_false.0].push((Vec::new(), state.label));
                match construct {
                    Some(Construct::Selection { merge }) => {
                        instruction(
                            &mut state.words,
                            op::SELECTION_MERGE,
                            &[state.labels[merge.0], 0],
                        );
                    }
                    _ => {
                        return Err(format!(
                            "`{}`: a branch without a merge block (the IR is not structured)",
                            state.function.name
                        ));
                    }
                }
                instruction(
                    &mut state.words,
                    op::BRANCH_CONDITIONAL,
                    &[condition, state.labels[if_true.0], state.labels[if_false.0]],
                );
            }
            Terminator::Return(value) => match value {
                Some(value) => match self.value(state, *value)? {
                    Value::Unit => instruction(&mut state.words, op::RETURN, &[]),
                    _ => {
                        let id = self.id(state, *value)?;
                        instruction(&mut state.words, op::RETURN_VALUE, &[id]);
                    }
                },
                None => instruction(&mut state.words, op::RETURN, &[]),
            },
            Terminator::Unreachable => instruction(&mut state.words, op::UNREACHABLE, &[]),
            Terminator::Trap(code) => {
                let code = match code {
                    TrapCode::IterationLimitExceeded => trap_codes::ITERATION_LIMIT_EXCEEDED,
                    TrapCode::PointOutsideTexture => trap_codes::POINT_OUTSIDE_TEXTURE,
                    _ => trap_codes::OTHER,
                };
                self.emit_trap(state, code);
            }
        }
        Ok(())
    }
}
