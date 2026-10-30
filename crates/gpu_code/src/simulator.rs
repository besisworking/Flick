//! Исполнитель SPIR-V на процессоре: выполняет модули, которые строит этот генератор, —
//! поток за потоком, по правилам Vulkan. Нужен проверкам (видеокарты в среде сборки нет) и
//! как эталон: то же ядро на процессоре (IR) и в SPIR-V должно давать те же байты.
//!
//! Он же проверяет форму модуля: ид объявлены один раз, у каждого условного перехода есть
//! точка слияния, типы операндов сходятся с командами.

use std::collections::HashMap;

use crate::Sampling;
use crate::spirv::{built_in, decoration, glsl, image, op, storage};
use intermediate_representation::srgb;

/// Ошибка модуля или исполнения.
pub type SimulationResult<T> = Result<T, String>;

#[derive(Debug, Clone, PartialEq)]
enum Type {
    Void,
    Bool,
    Int {
        signed: bool,
    },
    Float,
    Vector {
        element: u32,
        count: u32,
    },
    Struct(Vec<u32>),
    RuntimeArray(u32),
    /// Массив постоянной длины (общая память группы).
    Array {
        element: u32,
        length: u32,
    },
    Pointer {
        class: u32,
        pointee: u32,
    },
    Function,
    /// Двумерная картинка: для хранения (`Rgba8`) или для чтения сэмплером.
    Image {
        storage: bool,
    },
    SampledImage,
}

/// Значение во время исполнения. Целые хранятся битами (`u32`).
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Bool(bool),
    Word(u32),
    Float(f32),
    Composite(Vec<Value>),
    Pointer(Pointer),
    /// Картинка в привязке набора 0; `with_sampler` — картинка со сэмплером (до `OpImage`).
    Image {
        binding: u32,
        storage: bool,
        with_sampler: bool,
    },
    Undefined,
}

#[derive(Debug, Clone, PartialEq)]
enum Pointer {
    /// Переменная функции или потока и путь внутрь неё (номера полей).
    Variable {
        id: u32,
        frame: usize,
        path: Vec<u32>,
    },
    /// Байт в буфере (набор, привязка) или в константах запуска и тип значения там.
    Memory {
        buffer: MemoryArea,
        offset: usize,
        type_id: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum MemoryArea {
    /// Буфер (набор, привязка) и переменная, через которую к нему пришли.
    Buffer {
        set: u32,
        binding: u32,
        variable: u32,
    },
    PushConstants,
}

#[derive(Debug, Clone)]
struct Instruction {
    opcode: u16,
    operands: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
struct FunctionBody {
    parameters: Vec<u32>,
    /// Блоки: метка и команды (без самой метки).
    blocks: Vec<(u32, Vec<Instruction>)>,
}

/// Разобранный модуль.
pub struct Simulator {
    types: HashMap<u32, Type>,
    constants: HashMap<u32, Value>,
    globals: HashMap<u32, (u32, u32)>,
    member_offsets: HashMap<(u32, u32), u32>,
    array_strides: HashMap<u32, u32>,
    built_ins: HashMap<u32, u32>,
    locations: HashMap<u32, u32>,
    /// Переменные с `NonWritable`: запись в их буфер — ошибка модуля.
    read_only: Vec<u32>,
    bindings: HashMap<u32, (u32, u32)>,
    functions: HashMap<u32, FunctionBody>,
    entry_points: HashMap<String, (u32, [u32; 3])>,
    /// Точки входа: модель исполнения (0 — вершины, 4 — пиксели, 5 — ядро) и переменные
    /// входов и выходов в порядке объявления.
    entry_kinds: HashMap<String, (u32, Vec<u32>)>,
    /// Точки входа с началом координат в левом верхнем углу (`OriginUpperLeft`).
    upper_left_origins: Vec<u32>,
    glsl_set: u32,
}

/// Вызов шейдера для одной вершины или одного пикселя: входы по порядку полей (биты
/// каждого числа или каждой дорожки вектора) и константы рисунка.
pub struct ShaderCall<'a> {
    pub shader: &'a str,
    pub inputs: &'a [Vec<u32>],
    pub push_constants: &'a [u8],
    /// Текстуры шейдера: байты по привязкам и размеры (как у `Dispatch`).
    pub buffers: &'a [Vec<u8>],
    pub images: &'a [ImageSize],
}

/// Ответ шейдера: выходы по порядку (биты) и ловушка, если она была.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderResult {
    pub outputs: Vec<Vec<u32>>,
    pub trap: Option<GpuTrap>,
}

/// Запуск ядра: буферы (байты по привязкам набора 0), размеры картинок (их точки — в
/// буфере той же привязки), константы запуска, число потоков.
pub struct Dispatch<'a> {
    pub kernel: &'a str,
    pub threads: [u32; 3],
    pub buffers: &'a mut [Vec<u8>],
    pub images: &'a [ImageSize],
    pub push_constants: &'a [u8],
}

/// Картинка в привязке набора 0: ширина и высота. Её точки — в буфере той же привязки,
/// строками сверху вниз: по 4 байта RGBA (красный — первый), как в `R8G8B8A8_UNORM`, или,
/// у дробной (`float`), по четыре `float32`, как в `R32G32B32A32_SFLOAT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageSize {
    pub binding: u32,
    pub width: u32,
    pub height: u32,
    pub float: bool,
    /// Сэмплер привязки (как у `TextureBinding`).
    pub sampling: Sampling,
    /// Точки — в гамме sRGB (`Gpu.NewSrgbTexture`): картинка со сэмплером раскодирует их
    /// (`srgb::decode`, как эталон), картинка хранения отдаёт как есть.
    pub srgb: bool,
    /// Уровней детализации (1 — только сама картинка): точки уровней — подряд в буфере.
    pub levels: u32,
}

/// Ловушка, записанная потоком: код (`trap_codes`) и номер потока.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuTrap {
    pub code: u32,
    pub thread: u32,
}

struct Machine<'s, 'b> {
    simulator: &'s Simulator,
    buffers: &'b mut [Vec<u8>],
    images: &'b [ImageSize],
    push_constants: &'b [u8],
    trap_buffer: Vec<u8>,
    /// Переменные потока (Private, Input) и кадры вызовов.
    private: HashMap<u32, Value>,
    frames: Vec<HashMap<u32, Value>>,
    /// Общая память группы (переменные Workgroup).
    workgroup: HashMap<u32, Value>,
    steps: u64,
    /// Поток, который идёт сейчас (сквозной номер), и кто трогал память: в буферах — за
    /// весь запуск, в общей памяти группы — от барьера до барьера. Обычные (не неделимые)
    /// запись одного потока и чтение или запись другого в одном месте — гонка.
    invocation: u32,
    buffer_accesses: HashMap<(u32, usize), Access>,
    group_accesses: HashMap<(u32, Option<u32>), Access>,
}

/// Кто писал и кто читал место памяти.
#[derive(Debug, Clone, Copy, Default)]
struct Access {
    writer: Option<u32>,
    reader: Option<u32>,
    /// Читали несколько потоков.
    many_readers: bool,
}

/// Где остановилась функция точки входа: блок, команда в нём, откуда пришли в блок.
#[derive(Debug, Clone, Copy, Default)]
struct Cursor {
    block: usize,
    position: usize,
    previous_label: u32,
}

/// Чем кончился отрезок выполнения точки входа.
enum Status {
    Finished(Value),
    /// Поток ждёт группу у барьера.
    Barrier,
}

/// Поток, пока группа идёт от барьера к барьеру: его переменные, кадр точки входа, место,
/// запись ловушки.
struct Invocation {
    /// Сквозной номер потока (как `thread.index`).
    number: u32,
    private: HashMap<u32, Value>,
    frames: Vec<HashMap<u32, Value>>,
    cursor: Cursor,
    trap_buffer: Vec<u8>,
    is_finished: bool,
}

/// Указатель на переменную группы (а не потока): особый номер кадра.
const WORKGROUP_FRAME: usize = usize::MAX - 1;

impl Simulator {
    /// Разбирает модуль и проверяет его форму.
    pub fn new(words: &[u32]) -> SimulationResult<Simulator> {
        if words.len() < 5 || words[0] != 0x0723_0203 {
            return Err("not a SPIR-V module".to_string());
        }
        let bound = words[3];
        let mut simulator = Simulator {
            types: HashMap::new(),
            constants: HashMap::new(),
            globals: HashMap::new(),
            member_offsets: HashMap::new(),
            array_strides: HashMap::new(),
            built_ins: HashMap::new(),
            locations: HashMap::new(),
            read_only: Vec::new(),
            bindings: HashMap::new(),
            functions: HashMap::new(),
            entry_points: HashMap::new(),
            entry_kinds: HashMap::new(),
            upper_left_origins: Vec::new(),
            glsl_set: 0,
        };
        let mut defined: HashMap<u32, u16> = HashMap::new();
        let mut entry_names: Vec<(u32, String)> = Vec::new();
        let mut entry_details: Vec<(String, u32, Vec<u32>)> = Vec::new();
        let mut local_sizes: HashMap<u32, [u32; 3]> = HashMap::new();
        let mut current_function: Option<(u32, FunctionBody)> = None;
        let mut position = 5;
        while position < words.len() {
            let word = words[position];
            let count = (word >> 16) as usize;
            let opcode = (word & 0xFFFF) as u16;
            if count == 0 || position + count > words.len() {
                return Err(format!("a broken instruction at word {position}"));
            }
            let operands = words[position + 1..position + count].to_vec();
            position += count;
            // Результат команды — новый ид.
            if let Some(result) = result_id(opcode, &operands) {
                if result == 0 || result >= bound {
                    return Err(format!("id {result} is outside the bound {bound}"));
                }
                if defined.insert(result, opcode).is_some() {
                    return Err(format!("id {result} is defined twice"));
                }
            }
            let instruction = Instruction {
                opcode,
                operands: operands.clone(),
            };
            match opcode {
                op::EXT_INST_IMPORT => simulator.glsl_set = operands[0],
                op::ENTRY_POINT => {
                    let name = decode_string(&operands[2..]);
                    // Имя занимает слова до нуля включительно; дальше — переменные.
                    let name_words = name.len() / 4 + 1;
                    let interface = operands[2 + name_words..].to_vec();
                    entry_details.push((name.clone(), operands[0], interface));
                    entry_names.push((operands[1], name));
                }
                op::EXECUTION_MODE if operands.get(1) == Some(&17) => {
                    local_sizes.insert(operands[0], [operands[2], operands[3], operands[4]]);
                }
                op::EXECUTION_MODE if operands.get(1) == Some(&7) => {
                    simulator.upper_left_origins.push(operands[0]);
                }
                op::DECORATE => match operands[1] {
                    decoration::ARRAY_STRIDE => {
                        simulator.array_strides.insert(operands[0], operands[2]);
                    }
                    decoration::BUILT_IN => {
                        simulator.built_ins.insert(operands[0], operands[2]);
                    }
                    decoration::LOCATION => {
                        simulator.locations.insert(operands[0], operands[2]);
                    }
                    decoration::NON_WRITABLE => simulator.read_only.push(operands[0]),
                    decoration::DESCRIPTOR_SET => {
                        simulator.bindings.entry(operands[0]).or_insert((0, 0)).0 = operands[2];
                    }
                    decoration::BINDING => {
                        simulator.bindings.entry(operands[0]).or_insert((0, 0)).1 = operands[2];
                    }
                    _ => {}
                },
                op::MEMBER_DECORATE if operands[2] == decoration::OFFSET => {
                    simulator
                        .member_offsets
                        .insert((operands[0], operands[1]), operands[3]);
                }
                op::TYPE_VOID => {
                    simulator.types.insert(operands[0], Type::Void);
                }
                op::TYPE_BOOL => {
                    simulator.types.insert(operands[0], Type::Bool);
                }
                op::TYPE_INT => {
                    if operands[1] != 32 {
                        return Err("only 32-bit integers".to_string());
                    }
                    simulator.types.insert(
                        operands[0],
                        Type::Int {
                            signed: operands[2] == 1,
                        },
                    );
                }
                op::TYPE_FLOAT => {
                    simulator.types.insert(operands[0], Type::Float);
                }
                op::TYPE_VECTOR => {
                    simulator.types.insert(
                        operands[0],
                        Type::Vector {
                            element: operands[1],
                            count: operands[2],
                        },
                    );
                }
                op::TYPE_STRUCT => {
                    simulator
                        .types
                        .insert(operands[0], Type::Struct(operands[1..].to_vec()));
                }
                op::TYPE_ARRAY => {
                    let length = match simulator.constants.get(&operands[2]) {
                        Some(Value::Word(length)) => *length,
                        _ => return Err("an array length that is not a constant".to_string()),
                    };
                    simulator.types.insert(
                        operands[0],
                        Type::Array {
                            element: operands[1],
                            length,
                        },
                    );
                }
                op::CONSTANT_NULL => {
                    let zero = simulator.zero_of(operands[0]);
                    simulator.constants.insert(operands[1], zero);
                }
                op::TYPE_RUNTIME_ARRAY => {
                    simulator
                        .types
                        .insert(operands[0], Type::RuntimeArray(operands[1]));
                }
                op::TYPE_POINTER => {
                    simulator.types.insert(
                        operands[0],
                        Type::Pointer {
                            class: operands[1],
                            pointee: operands[2],
                        },
                    );
                }
                op::TYPE_FUNCTION => {
                    simulator.types.insert(operands[0], Type::Function);
                }
                op::TYPE_IMAGE => {
                    // Только то, что строит генератор: 2D `float`, без глубины, массива и
                    // мультисэмпла; со сэмплером (формат любой) или хранения `Rgba8`.
                    let storage = match (operands[6], operands[7]) {
                        (1, 0) => false,
                        (2, image::FORMAT_RGBA8 | image::FORMAT_RGBA32F) => true,
                        _ => return Err("an image that is neither sampled nor Rgba8".to_string()),
                    };
                    if operands[2] != image::DIMENSION_2D || operands[3..6] != [0, 0, 0] {
                        return Err("an image that is not a plain 2D image".to_string());
                    }
                    simulator.types.insert(operands[0], Type::Image { storage });
                }
                op::TYPE_SAMPLED_IMAGE => {
                    if simulator.types.get(&operands[1]) != Some(&Type::Image { storage: false }) {
                        return Err("a sampled image of a storage image".to_string());
                    }
                    simulator.types.insert(operands[0], Type::SampledImage);
                }
                op::CONSTANT => {
                    let value = match simulator.types.get(&operands[0]) {
                        Some(Type::Float) => Value::Float(f32::from_bits(operands[2])),
                        _ => Value::Word(operands[2]),
                    };
                    simulator.constants.insert(operands[1], value);
                }
                op::CONSTANT_TRUE | op::CONSTANT_FALSE => {
                    simulator
                        .constants
                        .insert(operands[1], Value::Bool(opcode == op::CONSTANT_TRUE));
                }
                op::UNDEF if current_function.is_none() => {
                    simulator.constants.insert(operands[1], Value::Undefined);
                }
                op::VARIABLE if current_function.is_none() => {
                    simulator
                        .globals
                        .insert(operands[1], (operands[0], operands[2]));
                }
                op::FUNCTION => {
                    current_function = Some((operands[1], FunctionBody::default()));
                }
                op::FUNCTION_PARAMETER => {
                    if let Some((_, body)) = &mut current_function {
                        body.parameters.push(operands[1]);
                    }
                }
                op::LABEL => {
                    if let Some((_, body)) = &mut current_function {
                        body.blocks.push((operands[0], Vec::new()));
                    }
                }
                op::FUNCTION_END => {
                    if let Some((id, body)) = current_function.take() {
                        simulator.functions.insert(id, body);
                    }
                }
                _ => {
                    if let Some((_, body)) = &mut current_function {
                        let Some((_, block)) = body.blocks.last_mut() else {
                            return Err("an instruction outside a block".to_string());
                        };
                        block.push(instruction);
                    }
                }
            }
        }
        for (function, name) in entry_names {
            let size = local_sizes.get(&function).copied().unwrap_or([1, 1, 1]);
            simulator.entry_points.insert(name, (function, size));
        }
        for (name, model, interface) in entry_details {
            let function = simulator.entry_points[&name].0;
            match model {
                5 if !local_sizes.contains_key(&function) => {
                    return Err(format!("kernel `{name}` has no group size"));
                }
                // Vulkan требует для пикселей начало координат в левом верхнем углу.
                4 if !simulator.upper_left_origins.contains(&function) => {
                    return Err(format!("fragment shader `{name}` has no `OriginUpperLeft`"));
                }
                0 | 4 | 5 => {}
                other => return Err(format!("entry `{name}`: unknown model {other}")),
            }
            for variable in &interface {
                match simulator.globals.get(variable) {
                    Some((_, storage::INPUT | storage::OUTPUT)) => {}
                    _ => {
                        return Err(format!(
                            "entry `{name}` lists {variable}, which is not an input or output"
                        ));
                    }
                }
                if model != 5
                    && !simulator.built_ins.contains_key(variable)
                    && !simulator.locations.contains_key(variable)
                {
                    return Err(format!(
                        "shader `{name}`: variable {variable} has neither a location nor a built-in"
                    ));
                }
            }
            simulator.entry_kinds.insert(name, (model, interface));
        }
        simulator.check_structure()?;
        Ok(simulator)
    }

    /// У каждого условного перехода — точка слияния; переходы ведут к меткам функции.
    fn check_structure(&self) -> SimulationResult<()> {
        for (id, body) in &self.functions {
            let labels: Vec<u32> = body.blocks.iter().map(|(label, _)| *label).collect();
            // Предшественники каждого блока: у `OpPhi` — ровно по значению от каждого.
            let mut predecessors: HashMap<u32, Vec<u32>> = HashMap::new();
            for (label, instructions) in &body.blocks {
                if let Some(last) = instructions.last() {
                    let targets: &[u32] = match last.opcode {
                        op::BRANCH => &last.operands[0..1],
                        op::BRANCH_CONDITIONAL => &last.operands[1..3],
                        _ => &[],
                    };
                    for target in targets {
                        predecessors.entry(*target).or_default().push(*label);
                    }
                }
            }
            if body
                .blocks
                .first()
                .is_some_and(|(entry, _)| predecessors.contains_key(entry))
            {
                return Err(format!(
                    "the entry block of function {id} is a branch target"
                ));
            }
            for (index, (label, instructions)) in body.blocks.iter().enumerate() {
                let mut phis_allowed = true;
                for instruction in instructions {
                    match instruction.opcode {
                        op::PHI => {
                            if !phis_allowed {
                                return Err(format!(
                                    "block {label}: `OpPhi` after other instructions"
                                ));
                            }
                            let mut parents: Vec<u32> = instruction.operands[2..]
                                .chunks(2)
                                .map(|pair| pair[1])
                                .collect();
                            let mut expected = predecessors.get(label).cloned().unwrap_or_default();
                            parents.sort_unstable();
                            expected.sort_unstable();
                            expected.dedup();
                            if parents != expected {
                                return Err(format!(
                                    "block {label}: `OpPhi` parents {parents:?} are not its predecessors {expected:?}"
                                ));
                            }
                        }
                        op::VARIABLE if index != 0 => {
                            return Err(format!(
                                "block {label}: a function variable outside the entry block"
                            ));
                        }
                        _ => phis_allowed = false,
                    }
                }
            }
            for (label, instructions) in &body.blocks {
                let Some(last) = instructions.last() else {
                    return Err(format!("block {label} of function {id} is empty"));
                };
                let before = instructions
                    .len()
                    .checked_sub(2)
                    .map(|index| &instructions[index]);
                match last.opcode {
                    op::BRANCH_CONDITIONAL => {
                        if !matches!(
                            before.map(|instruction| instruction.opcode),
                            Some(op::SELECTION_MERGE | op::LOOP_MERGE)
                        ) {
                            return Err(format!(
                                "block {label}: a conditional branch without a merge instruction"
                            ));
                        }
                        for target in &last.operands[1..3] {
                            if !labels.contains(target) {
                                return Err(format!("block {label}: a branch to an unknown label"));
                            }
                        }
                    }
                    op::BRANCH => {
                        if !labels.contains(&last.operands[0]) {
                            return Err(format!("block {label}: a branch to an unknown label"));
                        }
                    }
                    op::RETURN | op::RETURN_VALUE | op::UNREACHABLE => {}
                    other => {
                        return Err(format!("block {label} ends with opcode {other}"));
                    }
                }
                for instruction in instructions {
                    if matches!(instruction.opcode, op::SELECTION_MERGE | op::LOOP_MERGE) {
                        let count = if instruction.opcode == op::LOOP_MERGE {
                            2
                        } else {
                            1
                        };
                        for target in &instruction.operands[..count] {
                            if !labels.contains(target) {
                                return Err(format!(
                                    "block {label}: a merge into an unknown label"
                                ));
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Размер группы ядра.
    pub fn group_size(&self, kernel: &str) -> Option<[u32; 3]> {
        self.entry_points.get(kernel).map(|(_, size)| *size)
    }

    /// Выполняет ядро по всей сетке потоков. Ответ — первая ловушка (по номеру потока).
    pub fn run(&self, dispatch: Dispatch) -> SimulationResult<Option<GpuTrap>> {
        let Some(&(entry, size)) = self.entry_points.get(dispatch.kernel) else {
            return Err(format!("there is no kernel `{}`", dispatch.kernel));
        };
        if self
            .entry_kinds
            .get(dispatch.kernel)
            .map(|(model, _)| *model)
            != Some(5)
        {
            return Err(format!("`{}` is not a kernel", dispatch.kernel));
        }
        let groups: Vec<u32> = (0..3)
            .map(|axis| dispatch.threads[axis].div_ceil(size[axis]).max(1))
            .collect();
        let mut machine = Machine {
            simulator: self,
            buffers: dispatch.buffers,
            images: dispatch.images,
            push_constants: dispatch.push_constants,
            trap_buffer: crate::NO_TRAP.to_vec(),
            private: HashMap::new(),
            frames: Vec::new(),
            workgroup: HashMap::new(),
            steps: 0,
            invocation: 0,
            buffer_accesses: HashMap::new(),
            group_accesses: HashMap::new(),
        };
        let Some(body) = self.functions.get(&entry) else {
            return Err(format!("unknown function {entry}"));
        };
        let mut first_trap: Option<GpuTrap> = None;
        for group_z in 0..groups[2] {
            for group_y in 0..groups[1] {
                for group_x in 0..groups[0] {
                    let group = [group_x, group_y, group_z];
                    // Общая память группы — своя у каждой группы.
                    machine.workgroup.clear();
                    machine.group_accesses.clear();
                    for (&variable, &(type_id, class)) in &self.globals {
                        if class == storage::WORKGROUP
                            && let Some(Type::Pointer { pointee, .. }) = self.types.get(&type_id)
                        {
                            machine.workgroup.insert(variable, self.zero_of(*pointee));
                        }
                    }
                    let mut invocations = Vec::new();
                    for local_z in 0..size[2] {
                        for local_y in 0..size[1] {
                            for local_x in 0..size[0] {
                                let global = [
                                    group_x * size[0] + local_x,
                                    group_y * size[1] + local_y,
                                    group_z * size[2] + local_z,
                                ];
                                let local_index =
                                    local_x + local_y * size[0] + local_z * size[0] * size[1];
                                machine.start_invocation(
                                    global,
                                    local_index,
                                    group,
                                    [groups[0], groups[1], groups[2]],
                                );
                                let row = global[1] * dispatch.threads[0];
                                let plane = global[2] * dispatch.threads[0] * dispatch.threads[1];
                                invocations.push(Invocation {
                                    number: global[0] + row + plane,
                                    private: std::mem::take(&mut machine.private),
                                    frames: vec![HashMap::new()],
                                    cursor: Cursor::default(),
                                    trap_buffer: crate::NO_TRAP.to_vec(),
                                    is_finished: false,
                                });
                            }
                        }
                    }
                    // Потоки группы идут по очереди от барьера к барьеру.
                    loop {
                        let mut waiting = 0;
                        for invocation in invocations.iter_mut().filter(|item| !item.is_finished) {
                            machine.invocation = invocation.number;
                            std::mem::swap(&mut machine.private, &mut invocation.private);
                            std::mem::swap(&mut machine.frames, &mut invocation.frames);
                            std::mem::swap(&mut machine.trap_buffer, &mut invocation.trap_buffer);
                            let status = machine.run_blocks_from(body, &mut invocation.cursor);
                            std::mem::swap(&mut machine.private, &mut invocation.private);
                            std::mem::swap(&mut machine.frames, &mut invocation.frames);
                            std::mem::swap(&mut machine.trap_buffer, &mut invocation.trap_buffer);
                            match status? {
                                Status::Finished(_) => invocation.is_finished = true,
                                Status::Barrier => waiting += 1,
                            }
                        }
                        if waiting == 0 {
                            break;
                        }
                        // После барьера записанное в общую память видят все.
                        machine.group_accesses.clear();
                        if waiting != invocations.len() {
                            return Err(format!(
                                "group {group:?}: {waiting} of {} invocations wait at a barrier, the others have finished",
                                invocations.len()
                            ));
                        }
                    }
                    for invocation in &invocations {
                        let record = invocation.trap_buffer[0..4].try_into().unwrap_or([0xFF; 4]);
                        if let Some(trap) = crate::decode_trap(record)
                            && first_trap.is_none_or(|first| trap.thread < first.thread)
                        {
                            first_trap = Some(trap);
                        }
                    }
                }
            }
        }
        Ok(first_trap)
    }

    /// Нулевое значение типа (`OpConstantNull`, начальная память).
    fn zero_of(&self, type_id: u32) -> Value {
        match self.types.get(&type_id) {
            Some(Type::Bool) => Value::Bool(false),
            Some(Type::Float) => Value::Float(0.0),
            Some(Type::Vector { element, count }) => {
                Value::Composite((0..*count).map(|_| self.zero_of(*element)).collect())
            }
            Some(Type::Struct(members)) => {
                Value::Composite(members.iter().map(|member| self.zero_of(*member)).collect())
            }
            Some(Type::Array { element, length }) => {
                Value::Composite((0..*length).map(|_| self.zero_of(*element)).collect())
            }
            _ => Value::Word(0),
        }
    }

    /// Выполняет шейдер для одной вершины или одного пикселя.
    pub fn run_shader(&self, call: ShaderCall) -> SimulationResult<ShaderResult> {
        let Some(&(entry, _)) = self.entry_points.get(call.shader) else {
            return Err(format!("there is no shader `{}`", call.shader));
        };
        let Some((model, interface)) = self.entry_kinds.get(call.shader) else {
            return Err(format!("there is no shader `{}`", call.shader));
        };
        if *model == 5 {
            return Err(format!("`{}` is a kernel, not a shader", call.shader));
        }
        let mut buffers = call.buffers.to_vec();
        let mut machine = Machine {
            simulator: self,
            buffers: &mut buffers,
            images: call.images,
            push_constants: call.push_constants,
            trap_buffer: crate::NO_TRAP.to_vec(),
            private: HashMap::new(),
            frames: Vec::new(),
            workgroup: HashMap::new(),
            steps: 0,
            invocation: 0,
            buffer_accesses: HashMap::new(),
            group_accesses: HashMap::new(),
        };
        machine.start_invocation([0; 3], 0, [0; 3], [1; 3]);
        let mut inputs = call.inputs.iter();
        let mut outputs = Vec::new();
        for variable in interface {
            let (type_id, class) = self.globals[variable];
            let Type::Pointer { pointee, .. } = self.type_of(type_id)?.clone() else {
                return Err("an interface variable that is not a pointer".to_string());
            };
            if class == storage::INPUT {
                let Some(words) = inputs.next() else {
                    return Err(format!("shader `{}` takes more inputs", call.shader));
                };
                let value = self.value_from_words(pointee, words)?;
                machine.private.insert(*variable, value);
            } else {
                machine.private.insert(*variable, machine.zero(pointee));
                outputs.push(*variable);
            }
        }
        if inputs.next().is_some() {
            return Err(format!("shader `{}` takes fewer inputs", call.shader));
        }
        machine.call(entry, Vec::new())?;
        let trap = crate::decode_trap(machine.trap_buffer[0..4].try_into().unwrap_or([0xFF; 4]));
        let outputs = outputs
            .iter()
            .map(|variable| words_of(&machine.private[variable]))
            .collect();
        Ok(ShaderResult { outputs, trap })
    }

    /// Значение входа из битов: число или дорожки вектора.
    fn value_from_words(&self, type_id: u32, words: &[u32]) -> SimulationResult<Value> {
        let scalar = |type_id: u32, word: u32| match self.types.get(&type_id) {
            Some(Type::Float) => Value::Float(f32::from_bits(word)),
            _ => Value::Word(word),
        };
        match self.type_of(type_id)? {
            Type::Vector { element, count } if words.len() == *count as usize => Ok(
                Value::Composite(words.iter().map(|word| scalar(*element, *word)).collect()),
            ),
            Type::Int { .. } | Type::Float if words.len() == 1 => Ok(scalar(type_id, words[0])),
            other => Err(format!("{} words for an input of {other:?}", words.len())),
        }
    }

    fn type_of(&self, id: u32) -> SimulationResult<&Type> {
        self.types
            .get(&id)
            .ok_or_else(|| format!("unknown type {id}"))
    }

    fn member_offset(&self, struct_id: u32, member: u32) -> SimulationResult<usize> {
        self.member_offsets
            .get(&(struct_id, member))
            .map(|offset| *offset as usize)
            .ok_or_else(|| format!("member {member} of struct {struct_id} has no offset"))
    }
}

impl Machine<'_, '_> {
    fn start_invocation(
        &mut self,
        global: [u32; 3],
        local: u32,
        group: [u32; 3],
        groups: [u32; 3],
    ) {
        self.private.clear();
        for (&variable, &(type_id, class)) in &self.simulator.globals {
            let value = match self.simulator.built_ins.get(&variable) {
                Some(&built_in::GLOBAL_INVOCATION_ID) => words(&global),
                Some(&built_in::LOCAL_INVOCATION_INDEX) => Value::Word(local),
                Some(&built_in::WORKGROUP_ID) => words(&group),
                Some(&built_in::NUM_WORKGROUPS) => words(&groups),
                _ if class == storage::PRIVATE => {
                    let pointee = match self.simulator.types.get(&type_id) {
                        Some(Type::Pointer { pointee, .. }) => *pointee,
                        _ => 0,
                    };
                    self.zero(pointee)
                }
                _ => continue,
            };
            self.private.insert(variable, value);
        }
    }

    fn zero(&self, type_id: u32) -> Value {
        self.simulator.zero_of(type_id)
    }

    fn call(&mut self, function: u32, arguments: Vec<Value>) -> SimulationResult<Value> {
        let simulator = self.simulator;
        let Some(body) = simulator.functions.get(&function) else {
            return Err(format!("unknown function {function}"));
        };
        if self.frames.len() > 256 {
            return Err("calls are nested too deeply (recursion?)".to_string());
        }
        let mut frame: HashMap<u32, Value> = HashMap::new();
        for (parameter, argument) in body.parameters.iter().zip(arguments) {
            frame.insert(*parameter, argument);
        }
        self.frames.push(frame);
        let result = self.run_blocks_from(body, &mut Cursor::default());
        self.frames.pop();
        match result? {
            Status::Finished(value) => Ok(value),
            Status::Barrier => Err("a barrier inside a called function".to_string()),
        }
    }

    /// Выполняет функцию с места `cursor`, пока она не вернётся или (точка входа) не дойдёт
    /// до барьера; место сохраняется в `cursor`.
    fn run_blocks_from(
        &mut self,
        body: &FunctionBody,
        cursor: &mut Cursor,
    ) -> SimulationResult<Status> {
        let simulator = self.simulator;
        loop {
            let block_index = cursor.block;
            let previous_label = cursor.previous_label;
            let (label, instructions) = &body.blocks[block_index];
            let mut next: Option<u32> = None;
            while let Some(instruction) = instructions.get(cursor.position) {
                cursor.position += 1;
                self.steps += 1;
                if self.steps > 50_000_000 {
                    return Err("the kernel runs too long".to_string());
                }
                let operands = &instruction.operands;
                match instruction.opcode {
                    op::PHI => {
                        let mut chosen = None;
                        for pair in operands[2..].chunks(2) {
                            if pair[1] == previous_label {
                                chosen = Some(self.get(pair[0])?);
                            }
                        }
                        let Some(value) = chosen else {
                            return Err(format!(
                                "phi {} has no value from {previous_label}",
                                operands[1]
                            ));
                        };
                        self.set(operands[1], value);
                    }
                    op::SELECTION_MERGE | op::LOOP_MERGE => {}
                    op::BRANCH => next = Some(operands[0]),
                    op::BRANCH_CONDITIONAL => {
                        let condition = self.boolean(operands[0])?;
                        next = Some(if condition { operands[1] } else { operands[2] });
                    }
                    op::RETURN => return Ok(Status::Finished(Value::Undefined)),
                    op::RETURN_VALUE => return Ok(Status::Finished(self.get(operands[0])?)),
                    op::UNREACHABLE => return Err("reached `OpUnreachable`".to_string()),
                    op::CONTROL_BARRIER => {
                        // Барьер группы: область и память — группа.
                        if self.word(operands[0])? != 2 || self.word(operands[1])? != 2 {
                            return Err("a barrier that is not for the workgroup".to_string());
                        }
                        if self.frames.len() != 1 {
                            return Err("a barrier inside a called function".to_string());
                        }
                        return Ok(Status::Barrier);
                    }
                    _ => self.execute(instruction)?,
                }
            }
            let Some(next_label) = next else {
                return Err(format!("block {label} falls through"));
            };
            cursor.previous_label = *label;
            cursor.position = 0;
            cursor.block = body
                .blocks
                .iter()
                .position(|(candidate, _)| *candidate == next_label)
                .ok_or_else(|| format!("no block {next_label}"))?;
            let _ = simulator;
        }
    }

    fn set(&mut self, id: u32, value: Value) {
        if let Some(frame) = self.frames.last_mut() {
            frame.insert(id, value);
        }
    }

    fn get(&self, id: u32) -> SimulationResult<Value> {
        if let Some(value) = self.frames.last().and_then(|frame| frame.get(&id)) {
            return Ok(value.clone());
        }
        if let Some(value) = self.simulator.constants.get(&id) {
            return Ok(value.clone());
        }
        if self.simulator.globals.contains_key(&id) {
            return Ok(Value::Pointer(self.global_pointer(id)?));
        }
        Err(format!("value {id} is used before it is defined"))
    }

    fn global_pointer(&self, id: u32) -> SimulationResult<Pointer> {
        let (type_id, class) = self.simulator.globals[&id];
        let Type::Pointer { pointee, .. } = self.simulator.type_of(type_id)?.clone() else {
            return Err("a variable that is not a pointer".to_string());
        };
        Ok(match class {
            storage::STORAGE_BUFFER => {
                let (set, binding) = self.simulator.bindings.get(&id).copied().unwrap_or((0, 0));
                Pointer::Memory {
                    buffer: MemoryArea::Buffer {
                        set,
                        binding,
                        variable: id,
                    },
                    offset: 0,
                    type_id: pointee,
                }
            }
            storage::PUSH_CONSTANT => Pointer::Memory {
                buffer: MemoryArea::PushConstants,
                offset: 0,
                type_id: pointee,
            },
            storage::WORKGROUP => Pointer::Variable {
                id,
                frame: WORKGROUP_FRAME,
                path: Vec::new(),
            },
            _ => Pointer::Variable {
                id,
                frame: usize::MAX,
                path: Vec::new(),
            },
        })
    }

    fn word(&self, id: u32) -> SimulationResult<u32> {
        match self.get(id)? {
            Value::Word(word) => Ok(word),
            Value::Undefined => Ok(0),
            other => Err(format!("{id} is not an integer: {other:?}")),
        }
    }

    fn float(&self, id: u32) -> SimulationResult<f32> {
        match self.get(id)? {
            Value::Float(value) => Ok(value),
            Value::Undefined => Ok(0.0),
            other => Err(format!("{id} is not a float: {other:?}")),
        }
    }

    fn boolean(&self, id: u32) -> SimulationResult<bool> {
        match self.get(id)? {
            Value::Bool(value) => Ok(value),
            other => Err(format!("{id} is not a boolean: {other:?}")),
        }
    }

    fn is_float_type(&self, type_id: u32) -> bool {
        match self.simulator.types.get(&type_id) {
            Some(Type::Float) => true,
            Some(Type::Vector { element, .. }) => self.is_float_type(*element),
            _ => false,
        }
    }

    fn is_signed(&self, type_id: u32) -> bool {
        matches!(
            self.simulator.types.get(&type_id),
            Some(Type::Int { signed: true })
        )
    }

    /// Поэлементная операция над числами или векторами.
    fn lanes(&self, value: Value) -> Vec<Value> {
        match value {
            Value::Composite(parts) => parts,
            other => vec![other],
        }
    }

    fn map2(
        &self,
        type_id: u32,
        left: u32,
        right: u32,
        function: &dyn Fn(&Value, &Value) -> SimulationResult<Value>,
    ) -> SimulationResult<Value> {
        let left = self.get(left)?;
        let right = self.get(right)?;
        let vector = matches!(
            self.simulator.types.get(&type_id),
            Some(Type::Vector { .. })
        );
        if vector {
            let left = self.lanes(left);
            let right = self.lanes(right);
            let mut parts = Vec::new();
            for (left, right) in left.iter().zip(&right) {
                parts.push(function(left, right)?);
            }
            Ok(Value::Composite(parts))
        } else {
            function(&left, &right)
        }
    }

    fn execute(&mut self, instruction: &Instruction) -> SimulationResult<()> {
        let operands = &instruction.operands;
        let opcode = instruction.opcode;
        let float = |value: &Value| match value {
            Value::Float(value) => Ok(*value),
            Value::Undefined => Ok(0.0),
            other => Err(format!("not a float: {other:?}")),
        };
        let word = |value: &Value| match value {
            Value::Word(value) => Ok(*value),
            Value::Undefined => Ok(0),
            other => Err(format!("not an integer: {other:?}")),
        };
        match opcode {
            op::VARIABLE => {
                let Type::Pointer { pointee, .. } = self.simulator.type_of(operands[0])?.clone()
                else {
                    return Err("a variable that is not a pointer".to_string());
                };
                let zero = self.zero(pointee);
                let frame = self.frames.len() - 1;
                self.set(
                    operands[1],
                    Value::Pointer(Pointer::Variable {
                        id: operands[1],
                        frame,
                        path: Vec::new(),
                    }),
                );
                self.frames[frame].insert(variable_key(operands[1]), zero);
            }
            op::LOAD
                if self
                    .simulator
                    .globals
                    .get(&operands[2])
                    .map(|global| global.1)
                    == Some(storage::UNIFORM_CONSTANT) =>
            {
                let (type_id, _) = self.simulator.globals[&operands[2]];
                let pointee = match self.simulator.type_of(type_id)? {
                    Type::Pointer { pointee, .. } => *pointee,
                    _ => return Err("an image variable that is not a pointer".to_string()),
                };
                let (storage, with_sampler) = match self.simulator.type_of(pointee)? {
                    Type::Image { storage } => (*storage, false),
                    Type::SampledImage => (false, true),
                    other => return Err(format!("a uniform constant of {other:?}")),
                };
                let (set, binding) = self
                    .simulator
                    .bindings
                    .get(&operands[2])
                    .copied()
                    .ok_or("an image without a binding")?;
                if set != 0 {
                    return Err(format!("an image in set {set}"));
                }
                self.set(
                    operands[1],
                    Value::Image {
                        binding,
                        storage,
                        with_sampler,
                    },
                );
            }
            op::IMAGE => {
                let Value::Image {
                    binding,
                    with_sampler: true,
                    ..
                } = self.get(operands[2])?
                else {
                    return Err("`OpImage` of something that is not a sampled image".to_string());
                };
                self.set(
                    operands[1],
                    Value::Image {
                        binding,
                        storage: false,
                        with_sampler: false,
                    },
                );
            }
            op::IMAGE_QUERY_LEVELS => {
                let Value::Image {
                    binding,
                    storage: false,
                    with_sampler: false,
                } = self.get(operands[2])?
                else {
                    return Err(
                        "a level query of something that is not a sampled image".to_string()
                    );
                };
                let levels = self.image_levels(binding);
                self.set(operands[1], Value::Word(levels));
            }
            op::IMAGE_QUERY_SIZE | op::IMAGE_QUERY_SIZE_LOD => {
                let Value::Image {
                    binding,
                    storage,
                    with_sampler: false,
                } = self.get(operands[2])?
                else {
                    return Err("a size query of something that is not an image".to_string());
                };
                // Без уровня — только у картинки хранения; с уровнем — у картинки для
                // сэмплера (уровень 0: других нет).
                if storage != (opcode == op::IMAGE_QUERY_SIZE) {
                    return Err("a size query that does not fit the image".to_string());
                }
                if opcode == op::IMAGE_QUERY_SIZE_LOD && self.word(operands[3])? != 0 {
                    return Err("a size query of a level other than 0".to_string());
                }
                let [width, height] = self.image_size(binding)?;
                self.set(
                    operands[1],
                    Value::Composite(vec![Value::Word(width), Value::Word(height)]),
                );
            }
            op::IMAGE_FETCH | op::IMAGE_READ => {
                let Value::Image {
                    binding,
                    storage,
                    with_sampler: false,
                } = self.get(operands[2])?
                else {
                    return Err("reading a point of something that is not an image".to_string());
                };
                if storage != (opcode == op::IMAGE_READ) {
                    return Err("a point read that does not fit the image".to_string());
                }
                if opcode == op::IMAGE_FETCH
                    && (operands.get(4) != Some(&image::LOD_OPERAND)
                        || self.word(operands[5])? != 0)
                {
                    return Err("`OpImageFetch` without level 0".to_string());
                }
                let point = self.image_point(operands[3])?;
                let color = self.read_texel(binding, point, !storage)?;
                self.set(operands[1], color);
            }
            op::IMAGE_WRITE => {
                let Value::Image {
                    binding,
                    storage: true,
                    ..
                } = self.get(operands[0])?
                else {
                    return Err("writing into an image that is not a storage image".to_string());
                };
                let point = self.image_point(operands[1])?;
                let color = self.get(operands[2])?;
                self.write_texel(binding, point, &color)?;
            }
            op::IMAGE_SAMPLE_EXPLICIT_LOD => {
                let Value::Image {
                    binding,
                    with_sampler: true,
                    ..
                } = self.get(operands[2])?
                else {
                    return Err("sampling something that is not a sampled image".to_string());
                };
                if operands.get(4) != Some(&image::LOD_OPERAND) {
                    return Err("sampling without an explicit level".to_string());
                }
                let lod = self.float(operands[5])?;
                let point = match self.get(operands[3])? {
                    Value::Composite(parts) if parts.len() == 2 => {
                        [float(&parts[0])?, float(&parts[1])?]
                    }
                    other => return Err(format!("a sample point {other:?}")),
                };
                let color = self.sample_level(binding, point, lod)?;
                self.set(operands[1], color);
            }
            op::LOAD => {
                let Value::Pointer(pointer) = self.get(operands[2])? else {
                    return Err("loading through a non-pointer".to_string());
                };
                self.note_access(&pointer, false)?;
                let value = self.load(&pointer)?;
                self.set(operands[1], value);
            }
            op::STORE => {
                let Value::Pointer(pointer) = self.get(operands[0])? else {
                    return Err("storing through a non-pointer".to_string());
                };
                self.note_access(&pointer, true)?;
                let value = self.get(operands[1])?;
                self.store(&pointer, value)?;
            }
            op::ATOMIC_LOAD => {
                let pointer = self.atomic_pointer(operands[2], operands[3], &[operands[4]])?;
                let value = self.load(&pointer)?;
                self.set(operands[1], value);
            }
            op::ATOMIC_STORE => {
                let pointer = self.atomic_pointer(operands[0], operands[1], &[operands[2]])?;
                let value = self.get(operands[3])?;
                self.store(&pointer, value)?;
            }
            op::ATOMIC_EXCHANGE
            | op::ATOMIC_I_ADD
            | op::ATOMIC_I_SUB
            | op::ATOMIC_S_MIN
            | op::ATOMIC_U_MIN
            | op::ATOMIC_S_MAX
            | op::ATOMIC_U_MAX => {
                let pointer = self.atomic_pointer(operands[2], operands[3], &[operands[4]])?;
                let previous = word(&self.load(&pointer)?)?;
                let value = word(&self.get(operands[5])?)?;
                let updated = match opcode {
                    op::ATOMIC_EXCHANGE => value,
                    op::ATOMIC_I_ADD => previous.wrapping_add(value),
                    op::ATOMIC_I_SUB => previous.wrapping_sub(value),
                    op::ATOMIC_S_MIN => (previous as i32).min(value as i32) as u32,
                    op::ATOMIC_U_MIN => previous.min(value),
                    op::ATOMIC_S_MAX => (previous as i32).max(value as i32) as u32,
                    _ => previous.max(value),
                };
                self.store(&pointer, Value::Word(updated))?;
                self.set(operands[1], Value::Word(previous));
            }
            op::ATOMIC_COMPARE_EXCHANGE => {
                let pointer =
                    self.atomic_pointer(operands[2], operands[3], &[operands[4], operands[5]])?;
                let previous = word(&self.load(&pointer)?)?;
                let desired = word(&self.get(operands[6])?)?;
                let expected = word(&self.get(operands[7])?)?;
                if previous == expected {
                    self.store(&pointer, Value::Word(desired))?;
                }
                self.set(operands[1], Value::Word(previous));
            }
            op::ACCESS_CHAIN => {
                let Value::Pointer(base) = self.get(operands[2])? else {
                    return Err("an access chain of a non-pointer".to_string());
                };
                let mut indices = Vec::new();
                for index in &operands[3..] {
                    indices.push(self.word(*index)?);
                }
                let pointer = self.access(base, &indices)?;
                self.set(operands[1], Value::Pointer(pointer));
            }
            op::ARRAY_LENGTH => {
                let Value::Pointer(Pointer::Memory {
                    buffer, type_id, ..
                }) = self.get(operands[2])?
                else {
                    return Err("array length of a non-buffer".to_string());
                };
                let Type::Struct(members) = self.simulator.type_of(type_id)?.clone() else {
                    return Err("array length of a non-struct".to_string());
                };
                let array = members[operands[3] as usize];
                let stride = *self
                    .simulator
                    .array_strides
                    .get(&array)
                    .ok_or("no array stride")? as usize;
                let offset = self.simulator.member_offset(type_id, operands[3])?;
                let bytes = self.memory(buffer)?.len();
                let count = bytes.saturating_sub(offset) / stride.max(1);
                self.set(operands[1], Value::Word(count as u32));
            }
            op::COMPOSITE_CONSTRUCT => {
                let mut parts = Vec::new();
                for part in &operands[2..] {
                    parts.push(self.get(*part)?);
                }
                self.set(operands[1], Value::Composite(parts));
            }
            op::COMPOSITE_EXTRACT => {
                let mut value = self.get(operands[2])?;
                for index in &operands[3..] {
                    value = match value {
                        Value::Composite(parts) => parts
                            .get(*index as usize)
                            .cloned()
                            .ok_or("an extract out of range")?,
                        Value::Undefined => Value::Undefined,
                        other => return Err(format!("extract from {other:?}")),
                    };
                }
                self.set(operands[1], value);
            }
            op::COMPOSITE_INSERT => {
                let part = self.get(operands[2])?;
                let mut value = self.get(operands[3])?;
                if let Value::Composite(parts) = &mut value
                    && let Some(slot) = parts.get_mut(operands[4] as usize)
                {
                    *slot = part;
                }
                self.set(operands[1], value);
            }
            op::FUNCTION_CALL => {
                let mut arguments = Vec::new();
                for argument in &operands[3..] {
                    arguments.push(self.get(*argument)?);
                }
                let result = self.call(operands[2], arguments)?;
                self.set(operands[1], result);
            }
            op::EXT_INST => {
                if operands[2] != self.simulator.glsl_set {
                    return Err("an unknown instruction set".to_string());
                }
                let function = operands[3];
                // Целые функции: номера битов (у нуля — −1).
                if function == glsl::FIND_I_LSB || function == glsl::FIND_U_MSB {
                    let value = self.word(operands[4])?;
                    let found = match (value, function) {
                        (0, _) => u32::MAX,
                        (_, glsl::FIND_I_LSB) => value.trailing_zeros(),
                        _ => 31 - value.leading_zeros(),
                    };
                    self.set(operands[1], Value::Word(found));
                    return Ok(());
                }
                let argument = self.get(operands[4])?;
                let apply = |value: f32| match function {
                    glsl::TRUNC => Ok(value.trunc()),
                    glsl::FLOOR => Ok(value.floor()),
                    glsl::CEIL => Ok(value.ceil()),
                    glsl::ROUND_EVEN => Ok(value.round_ties_even()),
                    glsl::F_ABS => Ok(value.abs()),
                    glsl::SQRT => Ok(value.sqrt()),
                    other => Err(format!("GLSL.std.450 function {other}")),
                };
                let result = match argument {
                    Value::Composite(parts) => {
                        let mut results = Vec::new();
                        for part in parts {
                            results.push(Value::Float(apply(float(&part)?)?));
                        }
                        Value::Composite(results)
                    }
                    value => Value::Float(apply(float(&value)?)?),
                };
                self.set(operands[1], result);
            }
            op::BITCAST => {
                let value = self.get(operands[2])?;
                let target_float = self.is_float_type(operands[0]);
                let result = match (value, target_float) {
                    (Value::Float(value), false) => Value::Word(value.to_bits()),
                    (Value::Word(bits), true) => Value::Float(f32::from_bits(bits)),
                    (value, _) => value,
                };
                self.set(operands[1], result);
            }
            op::CONVERT_S_TO_F => {
                let value = self.word(operands[2])? as i32;
                self.set(operands[1], Value::Float(value as f32));
            }
            op::CONVERT_U_TO_F => {
                let value = self.word(operands[2])?;
                self.set(operands[1], Value::Float(value as f32));
            }
            op::CONVERT_F_TO_S => {
                let value = self.float(operands[2])?;
                self.set(operands[1], Value::Word((value as i32) as u32));
            }
            op::CONVERT_F_TO_U => {
                let value = self.float(operands[2])?;
                self.set(operands[1], Value::Word(value as u32));
            }
            op::S_NEGATE => {
                let value = self.word(operands[2])?;
                self.set(
                    operands[1],
                    Value::Word((value as i32).wrapping_neg() as u32),
                );
            }
            // Исполнитель считает пиксели по одному, соседей у них нет: разность — ноль
            // (уровень детализации по сжатию — 0). Рисование целиком сверяется на
            // видеокарте с эталоном, который соседей считает.
            op::DPDX_FINE | op::DPDY_FINE => {
                let zero = match self.get(operands[2])? {
                    Value::Composite(parts) => {
                        Value::Composite(parts.iter().map(|_| Value::Float(0.0)).collect())
                    }
                    _ => Value::Float(0.0),
                };
                self.set(operands[1], zero);
            }
            op::F_NEGATE => {
                let value = self.get(operands[2])?;
                let negated = match value {
                    Value::Composite(parts) => {
                        let mut results = Vec::new();
                        for part in parts {
                            results.push(Value::Float(-float(&part)?));
                        }
                        Value::Composite(results)
                    }
                    value => Value::Float(-float(&value)?),
                };
                self.set(operands[1], negated);
            }
            op::NOT => {
                let value = self.word(operands[2])?;
                self.set(operands[1], Value::Word(!value));
            }
            op::BIT_COUNT => {
                let value = self.word(operands[2])?;
                self.set(operands[1], Value::Word(value.count_ones()));
            }
            op::LOGICAL_NOT => {
                let value = self.boolean(operands[2])?;
                self.set(operands[1], Value::Bool(!value));
            }
            op::I_ADD
            | op::I_SUB
            | op::I_MUL
            | op::U_DIV
            | op::S_DIV
            | op::U_MOD
            | op::S_REM
            | op::BITWISE_AND
            | op::BITWISE_OR
            | op::BITWISE_XOR
            | op::SHIFT_LEFT_LOGICAL
            | op::SHIFT_RIGHT_LOGICAL
            | op::SHIFT_RIGHT_ARITHMETIC => {
                let left = self.word(operands[2])?;
                let right = self.word(operands[3])?;
                let result = match opcode {
                    op::I_ADD => left.wrapping_add(right),
                    op::I_SUB => left.wrapping_sub(right),
                    op::I_MUL => left.wrapping_mul(right),
                    op::U_DIV => left
                        .checked_div(right)
                        .ok_or("division by zero in OpUDiv")?,
                    op::S_DIV => (left as i32)
                        .checked_div(right as i32)
                        .ok_or("undefined OpSDiv")? as u32,
                    op::U_MOD => left
                        .checked_rem(right)
                        .ok_or("division by zero in OpUMod")?,
                    op::S_REM => (left as i32)
                        .checked_rem(right as i32)
                        .ok_or("undefined OpSRem")? as u32,
                    op::BITWISE_AND => left & right,
                    op::BITWISE_OR => left | right,
                    op::BITWISE_XOR => left ^ right,
                    op::SHIFT_LEFT_LOGICAL => left.checked_shl(right).ok_or("shift too large")?,
                    op::SHIFT_RIGHT_LOGICAL => left.checked_shr(right).ok_or("shift too large")?,
                    _ => (left as i32).checked_shr(right).ok_or("shift too large")? as u32,
                };
                self.set(operands[1], Value::Word(result));
            }
            op::I_ADD_CARRY | op::I_SUB_BORROW | op::U_MUL_EXTENDED | op::S_MUL_EXTENDED => {
                let left = self.word(operands[2])?;
                let right = self.word(operands[3])?;
                let (low, high) = match opcode {
                    op::I_ADD_CARRY => {
                        let (sum, carry) = left.overflowing_add(right);
                        (sum, u32::from(carry))
                    }
                    op::I_SUB_BORROW => {
                        let (difference, borrow) = left.overflowing_sub(right);
                        (difference, u32::from(borrow))
                    }
                    op::U_MUL_EXTENDED => {
                        let product = u64::from(left) * u64::from(right);
                        (product as u32, (product >> 32) as u32)
                    }
                    _ => {
                        let product = i64::from(left as i32) * i64::from(right as i32);
                        (product as u32, (product >> 32) as u32)
                    }
                };
                self.set(
                    operands[1],
                    Value::Composite(vec![Value::Word(low), Value::Word(high)]),
                );
            }
            op::F_ADD | op::F_SUB | op::F_MUL | op::F_DIV | op::F_REM => {
                let result = self.map2(operands[0], operands[2], operands[3], &|left, right| {
                    let (left, right) = (float(left)?, float(right)?);
                    Ok(Value::Float(match opcode {
                        op::F_ADD => left + right,
                        op::F_SUB => left - right,
                        op::F_MUL => left * right,
                        op::F_DIV => left / right,
                        _ => left % right,
                    }))
                })?;
                self.set(operands[1], result);
            }
            op::IS_NAN | op::IS_INF => {
                let value = self.float(operands[2])?;
                let result = if opcode == op::IS_NAN {
                    value.is_nan()
                } else {
                    value.is_infinite()
                };
                self.set(operands[1], Value::Bool(result));
            }
            op::LOGICAL_EQUAL | op::LOGICAL_NOT_EQUAL | op::LOGICAL_AND | op::LOGICAL_OR => {
                let left = self.boolean(operands[2])?;
                let right = self.boolean(operands[3])?;
                let result = match opcode {
                    op::LOGICAL_EQUAL => left == right,
                    op::LOGICAL_NOT_EQUAL => left != right,
                    op::LOGICAL_AND => left && right,
                    _ => left || right,
                };
                self.set(operands[1], Value::Bool(result));
            }
            op::SELECT => {
                let condition = self.boolean(operands[2])?;
                let value = self.get(if condition { operands[3] } else { operands[4] })?;
                self.set(operands[1], value);
            }
            op::I_EQUAL
            | op::I_NOT_EQUAL
            | op::U_LESS_THAN
            | op::U_LESS_THAN_EQUAL
            | op::U_GREATER_THAN
            | op::U_GREATER_THAN_EQUAL
            | op::S_LESS_THAN
            | op::S_LESS_THAN_EQUAL
            | op::S_GREATER_THAN
            | op::S_GREATER_THAN_EQUAL => {
                let left = word(&self.get(operands[2])?)?;
                let right = word(&self.get(operands[3])?)?;
                let (signed_left, signed_right) = (left as i32, right as i32);
                let result = match opcode {
                    op::I_EQUAL => left == right,
                    op::I_NOT_EQUAL => left != right,
                    op::U_LESS_THAN => left < right,
                    op::U_LESS_THAN_EQUAL => left <= right,
                    op::U_GREATER_THAN => left > right,
                    op::U_GREATER_THAN_EQUAL => left >= right,
                    op::S_LESS_THAN => signed_left < signed_right,
                    op::S_LESS_THAN_EQUAL => signed_left <= signed_right,
                    op::S_GREATER_THAN => signed_left > signed_right,
                    _ => signed_left >= signed_right,
                };
                self.set(operands[1], Value::Bool(result));
            }
            op::F_ORD_EQUAL
            | op::F_UNORD_NOT_EQUAL
            | op::F_ORD_LESS_THAN
            | op::F_ORD_LESS_THAN_EQUAL
            | op::F_ORD_GREATER_THAN
            | op::F_ORD_GREATER_THAN_EQUAL => {
                let left = self.float(operands[2])?;
                let right = self.float(operands[3])?;
                let result = match opcode {
                    op::F_ORD_EQUAL => left == right,
                    op::F_UNORD_NOT_EQUAL => left != right,
                    op::F_ORD_LESS_THAN => left < right,
                    op::F_ORD_LESS_THAN_EQUAL => left <= right,
                    op::F_ORD_GREATER_THAN => left > right,
                    _ => left >= right,
                };
                self.set(operands[1], Value::Bool(result));
            }
            other => return Err(format!("opcode {other} is not supported by the simulator")),
        }
        let _ = self.is_signed(0);
        Ok(())
    }

    fn image_size(&self, binding: u32) -> SimulationResult<[u32; 2]> {
        let size = self
            .images
            .iter()
            .find(|image| image.binding == binding)
            .ok_or_else(|| format!("no image at binding {binding}"))?;
        let bytes = self.buffers.get(binding as usize).map_or(0, Vec::len);
        let point_bytes = if size.float { 16 } else { 4 };
        let levels = size.levels.max(1);
        let points = level_start([size.width, size.height], levels);
        if bytes != points * point_bytes {
            return Err(format!(
                "the image at binding {binding} has {bytes} bytes, not {}×{}×{point_bytes} in {levels} levels",
                size.width, size.height
            ));
        }
        Ok([size.width, size.height])
    }

    fn image_levels(&self, binding: u32) -> u32 {
        self.images
            .iter()
            .find(|image| image.binding == binding)
            .map_or(1, |image| image.levels.max(1))
    }

    /// Дробная ли картинка (по четыре `float32` на точку).
    fn is_float_image(&self, binding: u32) -> bool {
        self.images
            .iter()
            .any(|image| image.binding == binding && image.float)
    }

    /// Точка картинки: вектор из двух `int32`.
    fn image_point(&self, id: u32) -> SimulationResult<[u32; 2]> {
        match self.get(id)? {
            Value::Composite(parts) if parts.len() == 2 => match (&parts[0], &parts[1]) {
                (Value::Word(x), Value::Word(y)) => Ok([*x, *y]),
                other => Err(format!("an image point {other:?}")),
            },
            other => Err(format!("an image point {other:?}")),
        }
    }

    /// Смещение точки в буфере картинки; за краем — ошибка модуля (генератор проверяет
    /// точку до чтения).
    fn texel_offset(&self, binding: u32, point: [u32; 2]) -> SimulationResult<usize> {
        self.texel_offset_at(binding, 0, point)
    }

    /// Смещение точки уровня `level` (размеры уровня — `max(1, размер >> level)`).
    fn texel_offset_at(
        &self,
        binding: u32,
        level: u32,
        [x, y]: [u32; 2],
    ) -> SimulationResult<usize> {
        let size = self.image_size(binding)?;
        let start = level_start(size, level);
        let [width, height] = level_size(size, level);
        if x >= width || y >= height {
            return Err(format!(
                "point ({x}, {y}) is outside the {width}×{height} image at binding {binding}"
            ));
        }
        let point_bytes = if self.is_float_image(binding) { 16 } else { 4 };
        Ok((start + y as usize * width as usize + x as usize) * point_bytes)
    }

    fn note_texel(&mut self, binding: u32, offset: usize, is_write: bool) -> SimulationResult<()> {
        let invocation = self.invocation;
        let access = self.buffer_accesses.entry((binding, offset)).or_default();
        check_access(
            access,
            invocation,
            is_write,
            &format!("image binding {binding}, byte {offset}"),
        )
    }

    /// Цвет точки: ступень `n` канала — `n / 255`.
    fn read_texel(
        &mut self,
        binding: u32,
        point: [u32; 2],
        sampled: bool,
    ) -> SimulationResult<Value> {
        self.read_texel_at(binding, 0, point, sampled)
    }

    fn read_texel_at(
        &mut self,
        binding: u32,
        level: u32,
        point: [u32; 2],
        sampled: bool,
    ) -> SimulationResult<Value> {
        let offset = self.texel_offset_at(binding, level, point)?;
        self.note_texel(binding, offset, false)?;
        if self.is_float_image(binding) {
            let bytes = &self.buffers[binding as usize][offset..offset + 16];
            return Ok(Value::Composite(
                bytes
                    .chunks_exact(4)
                    .map(|lane| {
                        Value::Float(f32::from_le_bytes([lane[0], lane[1], lane[2], lane[3]]))
                    })
                    .collect(),
            ));
        }
        let decode = sampled
            && self
                .images
                .iter()
                .any(|image| image.binding == binding && image.srgb);
        let bytes = &self.buffers[binding as usize][offset..offset + 4];
        Ok(Value::Composite(
            bytes
                .iter()
                .enumerate()
                .map(|(lane, byte)| {
                    let value = f32::from(*byte) / 255.0;
                    Value::Float(if decode && lane < 3 {
                        srgb::decode(value)
                    } else {
                        value
                    })
                })
                .collect(),
        ))
    }

    /// Запись цвета: канал обрезается до 0…1 (NaN — 0) и округляется до ближайшей ступени.
    fn write_texel(
        &mut self,
        binding: u32,
        point: [u32; 2],
        color: &Value,
    ) -> SimulationResult<()> {
        let offset = self.texel_offset(binding, point)?;
        self.note_texel(binding, offset, true)?;
        let Value::Composite(parts) = color else {
            return Err(format!("writing {color:?} into an image"));
        };
        if self.is_float_image(binding) {
            let mut bytes = [0u8; 16];
            for (lane, part) in parts.iter().take(4).enumerate() {
                let Value::Float(value) = part else {
                    return Err(format!("writing {part:?} into an image"));
                };
                bytes[lane * 4..lane * 4 + 4].copy_from_slice(&value.to_le_bytes());
            }
            self.buffers[binding as usize][offset..offset + 16].copy_from_slice(&bytes);
            return Ok(());
        }
        let mut bytes = [0u8; 4];
        for (lane, part) in parts.iter().take(4).enumerate() {
            let Value::Float(value) = part else {
                return Err(format!("writing {part:?} into an image"));
            };
            let scaled = value * 255.0;
            let clamped = if scaled > 0.0 { scaled.min(255.0) } else { 0.0 };
            bytes[lane] = clamped.round_ties_even() as u8;
        }
        self.buffers[binding as usize][offset..offset + 4].copy_from_slice(&bytes);
        Ok(())
    }

    /// Чтение по координатам с уровнем детализации `lod` по правилам Vulkan — шаги эталона
    /// `GpuTexture.Sample…Level`: уровень ограничен 0…(уровней − 1) (NaN — 0); у ближайшей
    /// точки — ближайший уровень, у сглаженного — смесь двух соседних.
    fn sample_level(&mut self, binding: u32, point: [f32; 2], lod: f32) -> SimulationResult<Value> {
        let last = (self.image_levels(binding) - 1) as f32;
        let raised = if lod > 0.0 { lod } else { 0.0 };
        let lod = if raised > last { last } else { raised };
        let nearest = self
            .images
            .iter()
            .find(|image| image.binding == binding)
            .is_some_and(|image| image.sampling.nearest);
        if nearest {
            let chosen = ((lod + 0.5).ceil() - 1.0) as u32;
            return self.sample_at(binding, point, chosen);
        }
        let floor = lod.floor();
        let fraction = lod - floor;
        let first = floor as u32;
        let lower = self.sample_at(binding, point, first)?;
        if fraction == 0.0 {
            return Ok(lower);
        }
        let upper = self.sample_at(binding, point, first + 1)?;
        let rest = 1.0 - fraction;
        let (Value::Composite(lower), Value::Composite(upper)) = (lower, upper) else {
            return Err("a sampled color that is not a vector".to_string());
        };
        let mut mixed = Vec::new();
        for (low, high) in lower.iter().zip(&upper) {
            let (Value::Float(low), Value::Float(high)) = (low, high) else {
                return Err("a sampled lane that is not a float".to_string());
            };
            mixed.push(Value::Float(low * rest + high * fraction));
        }
        Ok(Value::Composite(mixed))
    }

    /// Чтение одного уровня по координатам сэмплером привязки (размеры — уровня). Шаги и их
    /// порядок — как у эталона на процессоре (`GpuTexture.Sample…` в IR).
    fn sample_at(&mut self, binding: u32, point: [f32; 2], level: u32) -> SimulationResult<Value> {
        let size = level_size(self.image_size(binding)?, level);
        let sampling = self
            .images
            .iter()
            .find(|image| image.binding == binding)
            .map(|image| image.sampling)
            .unwrap_or_default();
        let mut axes = [(0u32, 0u32, 0.0f32); 2];
        for axis in 0..2 {
            let size_float = size[axis] as f32;
            let scaled = point[axis] * size_float;
            let shifted = if sampling.nearest {
                scaled
            } else {
                scaled - 0.5
            };
            let position = if shifted.is_finite() { shifted } else { 0.0 };
            let floor = position.floor();
            let weight = position - floor;
            let (first, second) = if sampling.clamped {
                let edge = |value: f32| value.max(0.0).min(size_float - 1.0) as u32;
                (edge(floor), edge(floor + 1.0))
            } else {
                let wrapped = floor - size_float * (floor / size_float).floor();
                let first = if (0.0..size_float).contains(&wrapped) {
                    wrapped as u32
                } else {
                    0
                };
                let second = if first + 1 == size[axis] {
                    0
                } else {
                    first + 1
                };
                (first, second)
            };
            axes[axis] = (first, second, weight);
        }
        let [(x0, x1, alpha), (y0, y1, beta)] = axes;
        if sampling.nearest {
            return self.read_texel_at(binding, level, [x0, y0], true);
        }
        let corners = [
            (x0, y0, (1.0 - alpha) * (1.0 - beta)),
            (x1, y0, alpha * (1.0 - beta)),
            (x0, y1, (1.0 - alpha) * beta),
            (x1, y1, alpha * beta),
        ];
        let mut total = [0.0f32; 4];
        for (number, (x, y, weight)) in corners.into_iter().enumerate() {
            let Value::Composite(color) = self.read_texel_at(binding, level, [x, y], true)? else {
                return Err("a texel that is not a color".to_string());
            };
            for lane in 0..4 {
                let Value::Float(channel) = color[lane] else {
                    return Err("a texel channel that is not a float".to_string());
                };
                let part = channel * weight;
                total[lane] = if number == 0 {
                    part
                } else {
                    total[lane] + part
                };
            }
        }
        Ok(Value::Composite(total.map(Value::Float).to_vec()))
    }

    fn memory(&self, area: MemoryArea) -> SimulationResult<&[u8]> {
        match area {
            MemoryArea::PushConstants => Ok(self.push_constants),
            MemoryArea::Buffer {
                set: 1, binding: 0, ..
            } => Ok(&self.trap_buffer),
            MemoryArea::Buffer {
                set: 0, binding, ..
            } => self
                .buffers
                .get(binding as usize)
                .map(Vec::as_slice)
                .ok_or_else(|| format!("no buffer at binding {binding}")),
            MemoryArea::Buffer { set, binding, .. } => Err(format!("no buffer {set}:{binding}")),
        }
    }

    fn memory_mut(&mut self, area: MemoryArea) -> SimulationResult<&mut Vec<u8>> {
        match area {
            MemoryArea::PushConstants => Err("push constants are read-only".to_string()),
            MemoryArea::Buffer {
                set: 1, binding: 0, ..
            } => Ok(&mut self.trap_buffer),
            MemoryArea::Buffer {
                set: 0, binding, ..
            } => self
                .buffers
                .get_mut(binding as usize)
                .ok_or_else(|| format!("no buffer at binding {binding}")),
            MemoryArea::Buffer { set, binding, .. } => Err(format!("no buffer {set}:{binding}")),
        }
    }

    fn access(&self, base: Pointer, indices: &[u32]) -> SimulationResult<Pointer> {
        match base {
            Pointer::Variable {
                id,
                frame,
                mut path,
            } => {
                path.extend_from_slice(indices);
                Ok(Pointer::Variable { id, frame, path })
            }
            Pointer::Memory {
                buffer,
                mut offset,
                mut type_id,
            } => {
                for index in indices {
                    match self.simulator.type_of(type_id)?.clone() {
                        Type::Struct(members) => {
                            offset += self.simulator.member_offset(type_id, *index)?;
                            type_id = members[*index as usize];
                        }
                        Type::RuntimeArray(element) => {
                            let stride = *self
                                .simulator
                                .array_strides
                                .get(&type_id)
                                .ok_or("no array stride")?;
                            offset += *index as usize * stride as usize;
                            type_id = element;
                        }
                        Type::Vector { element, .. } => {
                            offset += 4 * *index as usize;
                            type_id = element;
                        }
                        other => return Err(format!("an access chain into {other:?}")),
                    }
                }
                Ok(Pointer::Memory {
                    buffer,
                    offset,
                    type_id,
                })
            }
        }
    }

    fn load(&self, pointer: &Pointer) -> SimulationResult<Value> {
        match pointer {
            Pointer::Variable { id, frame, path } => {
                let mut value = if *frame == WORKGROUP_FRAME {
                    self.workgroup
                        .get(id)
                        .cloned()
                        .ok_or("an unknown group variable")?
                } else if *frame == usize::MAX {
                    self.private
                        .get(id)
                        .cloned()
                        .ok_or("an unknown thread variable")?
                } else {
                    self.frames[*frame]
                        .get(&variable_key(*id))
                        .cloned()
                        .ok_or("an unknown function variable")?
                };
                for index in path {
                    value = match value {
                        Value::Composite(parts) => parts
                            .get(*index as usize)
                            .cloned()
                            .ok_or("a member out of range")?,
                        other => return Err(format!("member of {other:?}")),
                    };
                }
                Ok(value)
            }
            Pointer::Memory {
                buffer,
                offset,
                type_id,
            } => {
                let bytes = self.memory(*buffer)?;
                self.read_bytes(bytes, *offset, *type_id)
            }
        }
    }

    fn read_bytes(&self, bytes: &[u8], offset: usize, type_id: u32) -> SimulationResult<Value> {
        let read_word = |offset: usize| -> SimulationResult<u32> {
            bytes
                .get(offset..offset + 4)
                .map(|slice| u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
                .ok_or_else(|| format!("a read outside the buffer at byte {offset}"))
        };
        Ok(match self.simulator.type_of(type_id)?.clone() {
            Type::Int { .. } => Value::Word(read_word(offset)?),
            Type::Float => Value::Float(f32::from_bits(read_word(offset)?)),
            Type::Bool => Value::Bool(read_word(offset)? != 0),
            Type::Vector { count, .. } => {
                let mut parts = Vec::new();
                for lane in 0..count as usize {
                    parts.push(Value::Float(f32::from_bits(read_word(offset + 4 * lane)?)));
                }
                Value::Composite(parts)
            }
            Type::Struct(members) => {
                let mut parts = Vec::new();
                for (index, member) in members.iter().enumerate() {
                    let member_offset = self.simulator.member_offset(type_id, index as u32)?;
                    parts.push(self.read_bytes(bytes, offset + member_offset, *member)?);
                }
                Value::Composite(parts)
            }
            other => return Err(format!("reading {other:?} from memory")),
        })
    }

    /// Обычное чтение или запись общей памяти: проверка на гонку с другими потоками.
    fn note_access(&mut self, pointer: &Pointer, is_write: bool) -> SimulationResult<()> {
        let invocation = self.invocation;
        let check = |access: &mut Access, place: &str| -> SimulationResult<()> {
            check_access(access, invocation, is_write, place)
        };
        match pointer {
            Pointer::Memory {
                buffer:
                    MemoryArea::Buffer {
                        set: 0, binding, ..
                    },
                offset,
                type_id,
            } => {
                let binding = *binding;
                for word in self.word_offsets(*type_id, *offset)? {
                    let access = self.buffer_accesses.entry((binding, word)).or_default();
                    check(access, &format!("binding {binding}, byte {word}"))?;
                }
            }
            Pointer::Variable {
                id,
                frame: WORKGROUP_FRAME,
                path,
            } => {
                let key = (*id, path.first().copied());
                let access = self.group_accesses.entry(key).or_default();
                check(access, &format!("group memory {id}{:?}", path.first()))?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Смещения 32-битных слов значения типа `type_id` в памяти.
    fn word_offsets(&self, type_id: u32, offset: usize) -> SimulationResult<Vec<usize>> {
        Ok(match self.simulator.type_of(type_id)?.clone() {
            Type::Int { .. } | Type::Float | Type::Bool => vec![offset],
            Type::Vector { count, .. } => {
                (0..count as usize).map(|lane| offset + 4 * lane).collect()
            }
            Type::Struct(members) => {
                let mut words = Vec::new();
                for (index, member) in members.iter().enumerate() {
                    let member_offset = self.simulator.member_offset(type_id, index as u32)?;
                    words.extend(self.word_offsets(*member, offset + member_offset)?);
                }
                words
            }
            other => return Err(format!("memory of {other:?}")),
        })
    }

    /// Указатель неделимой операции: 32-битное целое в буфере; область — устройство или
    /// группа, порядок памяти — без ограничений (`Relaxed`) или с ними.
    fn atomic_pointer(
        &self,
        pointer: u32,
        scope: u32,
        semantics: &[u32],
    ) -> SimulationResult<Pointer> {
        let Value::Pointer(pointer) = self.get(pointer)? else {
            return Err("an atomic operation through a non-pointer".to_string());
        };
        let type_id = match &pointer {
            Pointer::Memory { type_id, .. } => *type_id,
            Pointer::Variable { .. } => {
                return Err("an atomic operation on a variable".to_string());
            }
        };
        if !matches!(self.simulator.type_of(type_id)?, Type::Int { .. }) {
            return Err("an atomic operation on a non-integer".to_string());
        }
        // Области SPIR-V: 1 — устройство, 2 — группа.
        if !matches!(self.word(scope)?, 1 | 2) {
            return Err("an atomic operation with an unexpected scope".to_string());
        }
        for semantics in semantics {
            self.word(*semantics)?;
        }
        Ok(pointer)
    }

    fn store(&mut self, pointer: &Pointer, value: Value) -> SimulationResult<()> {
        match pointer {
            Pointer::Variable { id, frame, path } => {
                let slot = if *frame == WORKGROUP_FRAME {
                    self.workgroup
                        .get_mut(id)
                        .ok_or("an unknown group variable")?
                } else if *frame == usize::MAX {
                    self.private
                        .get_mut(id)
                        .ok_or("an unknown thread variable")?
                } else {
                    self.frames[*frame]
                        .get_mut(&variable_key(*id))
                        .ok_or("an unknown function variable")?
                };
                let mut target = slot;
                for index in path {
                    target = match target {
                        Value::Composite(parts) => parts
                            .get_mut(*index as usize)
                            .ok_or("a member out of range")?,
                        other => return Err(format!("member of {other:?}")),
                    };
                }
                *target = value;
                Ok(())
            }
            Pointer::Memory {
                buffer,
                offset,
                type_id,
            } => {
                if let MemoryArea::Buffer {
                    set,
                    binding,
                    variable,
                } = buffer
                    && self.simulator.read_only.contains(variable)
                {
                    return Err(format!(
                        "a write into the `NonWritable` buffer (set {set}, binding {binding})"
                    ));
                }
                let mut bytes = std::mem::take(self.memory_mut(*buffer)?);
                let result = self.write_bytes(&mut bytes, *offset, *type_id, &value);
                *self.memory_mut(*buffer)? = bytes;
                result
            }
        }
    }

    fn write_bytes(
        &self,
        bytes: &mut [u8],
        offset: usize,
        type_id: u32,
        value: &Value,
    ) -> SimulationResult<()> {
        let mut write_word = |offset: usize, word: u32| -> SimulationResult<()> {
            let slice = bytes
                .get_mut(offset..offset + 4)
                .ok_or_else(|| format!("a write outside the buffer at byte {offset}"))?;
            slice.copy_from_slice(&word.to_le_bytes());
            Ok(())
        };
        match (self.simulator.type_of(type_id)?.clone(), value) {
            (_, Value::Undefined) => Ok(()),
            (Type::Int { .. }, Value::Word(word)) => write_word(offset, *word),
            (Type::Float, Value::Float(number)) => write_word(offset, number.to_bits()),
            (Type::Vector { .. }, Value::Composite(parts)) => {
                for (lane, part) in parts.iter().enumerate() {
                    if let Value::Float(number) = part {
                        write_word(offset + 4 * lane, number.to_bits())?;
                    }
                }
                Ok(())
            }
            (Type::Struct(members), Value::Composite(parts)) => {
                for (index, (member, part)) in members.iter().zip(parts).enumerate() {
                    let member_offset = self.simulator.member_offset(type_id, index as u32)?;
                    self.write_bytes(bytes, offset + member_offset, *member, part)?;
                }
                Ok(())
            }
            (target, value) => Err(format!("writing {value:?} as {target:?}")),
        }
    }
}

/// Гонка: обычные запись одного потока и чтение или запись другого в одном месте.
fn check_access(
    access: &mut Access,
    invocation: u32,
    is_write: bool,
    place: &str,
) -> SimulationResult<()> {
    let other_writer = access.writer.filter(|writer| *writer != invocation);
    let other_reader =
        access.many_readers || access.reader.is_some_and(|reader| reader != invocation);
    if let Some(writer) = other_writer {
        return Err(format!(
            "a data race: invocations {writer} and {invocation} use {place}, and {writer} writes it"
        ));
    }
    if is_write {
        if other_reader {
            return Err(format!(
                "a data race: invocation {invocation} writes {place}, which another invocation reads"
            ));
        }
        access.writer = Some(invocation);
    } else {
        match access.reader {
            None => access.reader = Some(invocation),
            Some(reader) if reader != invocation => access.many_readers = true,
            Some(_) => {}
        }
    }
    Ok(())
}

/// Значение переменной функции хранится в кадре под этим ключом (ид указателя занят самим
/// указателем).
fn variable_key(id: u32) -> u32 {
    id | 0x8000_0000
}

/// Биты значения выхода: число или дорожки вектора.
fn words_of(value: &Value) -> Vec<u32> {
    match value {
        Value::Word(word) => vec![*word],
        Value::Float(number) => vec![number.to_bits()],
        Value::Bool(flag) => vec![u32::from(*flag)],
        Value::Composite(parts) => parts.iter().flat_map(words_of).collect(),
        Value::Pointer(_) | Value::Image { .. } | Value::Undefined => vec![0],
    }
}

fn words(values: &[u32; 3]) -> Value {
    Value::Composite(values.iter().map(|value| Value::Word(*value)).collect())
}

fn decode_string(words: &[u32]) -> String {
    let mut bytes = Vec::new();
    'outer: for word in words {
        for byte in word.to_le_bytes() {
            if byte == 0 {
                break 'outer;
            }
            bytes.push(byte);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Ид результата команды, если он у неё есть.
fn result_id(opcode: u16, operands: &[u32]) -> Option<u32> {
    match opcode {
        op::EXT_INST_IMPORT
        | op::TYPE_VOID
        | op::TYPE_BOOL
        | op::TYPE_INT
        | op::TYPE_FLOAT
        | op::TYPE_VECTOR
        | op::TYPE_RUNTIME_ARRAY
        | op::TYPE_ARRAY
        | op::TYPE_STRUCT
        | op::TYPE_POINTER
        | op::TYPE_FUNCTION
        | op::TYPE_IMAGE
        | op::TYPE_SAMPLED_IMAGE
        | op::LABEL => operands.first().copied(),
        op::NAME
        | op::EXTENSION
        | op::MEMORY_MODEL
        | op::ENTRY_POINT
        | op::EXECUTION_MODE
        | op::CAPABILITY
        | op::DECORATE
        | op::MEMBER_DECORATE
        | op::STORE
        | op::IMAGE_WRITE
        | op::ATOMIC_STORE
        | op::CONTROL_BARRIER
        | op::FUNCTION_END
        | op::SELECTION_MERGE
        | op::LOOP_MERGE
        | op::BRANCH
        | op::BRANCH_CONDITIONAL
        | op::RETURN
        | op::RETURN_VALUE
        | op::UNREACHABLE => None,
        _ => operands.get(1).copied(),
    }
}

/// Размеры уровня: `max(1, размер >> level)`.
fn level_size([width, height]: [u32; 2], level: u32) -> [u32; 2] {
    let shrink = |size: u32| size.checked_shr(level).unwrap_or(0).max(1);
    [shrink(width), shrink(height)]
}

/// Сколько точек у уровней до `level`.
fn level_start(size: [u32; 2], level: u32) -> usize {
    (0..level)
        .map(|step| {
            let [width, height] = level_size(size, step);
            width as usize * height as usize
        })
        .sum()
}
