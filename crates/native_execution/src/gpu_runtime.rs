//! `Gpu.Run` и `Gpu.Draw` из машинного кода на настоящей видеокарте.
//!
//! Машинный код зовёт `flick_runtime_gpu_run(ядро, x, y, z, адреса)` (`machine_code::
//! GPU_RUN_NAME`) и `flick_runtime_gpu_draw` (`GPU_DRAW_NAME`). Если программа подключена к видеокарте (`attach_gpu`), здесь байты
//! массивов и текстур читаются из памяти программы по раскладке `DataLayout`, ядро
//! выполняется через `gpu_device`, и записанные массивы и текстуры копируются обратно.
//! Без видеокарты ответ — 0, и то же ядро выполняется циклами на процессоре.
//!
//! Если видеокарта отказала (ошибка Vulkan до запуска), программа об этом узнаёт одной
//! строкой, и все ядра дальше идут на процессоре: до конца запуска видеокарта не меняла
//! память программы, поэтому повтор на процессоре даёт тот же ответ.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use gpu_code::GpuProgram;
use gpu_code::simulator::{Dispatch, GpuTrap, ImageSize};
use gpu_device::{
    Blending, DrawCall, Faces, GpuDevice, Presenter, ResidentState, SharedBinding, SharedDrawing,
    SharedSpan,
};
use intermediate_representation::{DataLayout, IrType, Module};
use runtime_interface::RuntimeTrap;

mod image;

/// Видеокарта программы и что нужно знать о каждом ядре.
pub struct GpuRunner {
    device: GpuDevice,
    /// Видеокарта отказала: дальше ядра и рисование идут на процессоре. Сама видеокарта не
    /// закрывается — в её общей памяти живут массивы программы.
    failed: bool,
    program: GpuProgram,
    /// План ядра по номеру его функции IR.
    kernels: HashMap<usize, KernelPlan>,
    /// План шейдера по номеру его функции IR.
    shaders: HashMap<usize, ShaderPlan>,
    /// Где поля у структур текстуры и буфера глубины.
    texture_fields: Option<ImageFields>,
    depth_fields: Option<ImageFields>,
    /// Вывод кадров `Screen.Show` прямо видеокартой — в окно с этим `HWND`.
    presenter: Option<(usize, Presenter)>,
    /// Вывод видеокартой не удался: кадры показывает окно (одна строка об этом).
    present_failed: bool,
}

impl Drop for GpuRunner {
    fn drop(&mut self) {
        if let Some((_, presenter)) = self.presenter.take() {
            self.device.destroy_presenter(presenter);
        }
    }
}

/// Смещения полей `GpuTexture` / `GpuDepthBuffer`: ширина, высота, массив точек.
#[derive(Clone, Copy)]
struct ImageFields {
    width: u64,
    height: u64,
    points: u64,
    /// Число уровней детализации (у текстур).
    levels: Option<u64>,
    /// Отметка sRGB (только у `GpuTexture`).
    srgb: Option<u64>,
}

/// Шейдер рисования: имя точки входа, настройки и что делать с его значениями.
struct ShaderPlan {
    name: String,
    /// Смещение массива у `GpuArray` входов (у вершинного шейдера).
    items_offset: u64,
    blending: Blending,
    faces: Faces,
    /// Параметры после первого: значения в константы и текстуры (только `shared`).
    parameters: Vec<ParameterPlan>,
    /// Наибольшая привязка текстуры + 1.
    binding_end: usize,
}

/// Как превратить аргументы ядра в запуск.
struct KernelPlan {
    name: String,
    push_constant_size: u32,
    parameters: Vec<ParameterPlan>,
    /// Сколько привязок набора 0 (массивы и текстуры по порядку параметров).
    binding_count: usize,
    /// Где в константах слово «какие записываемые текстуры — sRGB».
    srgb_mask_offset: Option<u32>,
}

/// Аргумент ядра после `GpuThread`.
enum ParameterPlan {
    /// `GpuArray<T>` / `GpuArrayAtomic<T>`: где в структуре массив и размер элемента.
    Array {
        binding: usize,
        items_offset: u64,
        element_size: u64,
        is_written: bool,
    },
    /// `GpuTexture` (или дробная `GpuTextureFloat`, `is_float`): где ширина, высота и точки.
    Texture {
        binding: usize,
        width_offset: u64,
        height_offset: u64,
        texels_offset: u64,
        is_written: bool,
        is_float: bool,
        sampling: gpu_code::Sampling,
        /// Число уровней детализации.
        levels_offset: Option<u64>,
        /// Отметка sRGB у `GpuTexture` (у дробной — нет).
        srgb_offset: Option<u64>,
    },
    /// Значение: байты в константы запуска.
    Value {
        push_offset: u32,
        size: u64,
        is_boolean: bool,
    },
}

/// Всё, что видеокарте нужно знать о программе, без IR: модуль SPIR-V и планы ядер и
/// шейдеров (где в памяти программы их массивы, текстуры и значения). Его можно сохранить
/// в готовую программу (`flick build`): `encode` и `decode`.
pub struct GpuSetup {
    program: GpuProgram,
    kernels: HashMap<usize, KernelPlan>,
    shaders: HashMap<usize, ShaderPlan>,
    texture_fields: Option<ImageFields>,
    depth_fields: Option<ImageFields>,
}

impl GpuSetup {
    /// Связывает модуль SPIR-V программы с её функциями IR (ядра и шейдеры — по полным
    /// именам). `fragment_settings` — смешивание и стороны пиксельных шейдеров по именам.
    pub fn new(
        program: GpuProgram,
        module: &Module,
        fragment_settings: &[(String, Blending, Faces)],
    ) -> Result<GpuSetup, String> {
        let layout = DataLayout::new(module);
        let image_fields = |name: &str| {
            module
                .structs
                .iter()
                .position(|structure| structure.name == name)
                .map(|id| {
                    let offsets = &layout.structs[id].field_offsets;
                    ImageFields {
                        width: offsets[1],
                        height: offsets[2],
                        points: offsets[3],
                        levels: offsets.get(4).copied(),
                        srgb: (name == "GpuTexture")
                            .then(|| offsets.get(5).copied())
                            .flatten(),
                    }
                })
        };
        // У дробной текстуры поля лежат там же, где у обычной.
        let texture_fields = image_fields("GpuTexture").or_else(|| image_fields("GpuTextureFloat"));
        let depth_fields = image_fields("GpuDepthBuffer");
        let mut shaders = HashMap::new();
        for interface in &program.shaders {
            let Some(function_index) = module
                .functions
                .iter()
                .position(|function| function.name == interface.name)
            else {
                return Err(format!("shader `{}` is not in the program", interface.name));
            };
            let function = &module.functions[function_index];
            // `GpuArray` входов: смещение массива в структуре.
            let input_type = function
                .parameters
                .first()
                .map(|parameter| function.value_type(*parameter).clone());
            let items_offset = module
                .structs
                .iter()
                .enumerate()
                .find(|(_, structure)| {
                    structure.name == "GpuArray"
                        && matches!(&structure.fields[1].1, IrType::Array(element) if Some(element.as_ref()) == input_type.as_ref())
                })
                .map_or(8, |(id, _)| layout.structs[id].field_offsets[1]);
            let mut parameters = Vec::new();
            let mut binding_end = 0usize;
            let mut values = interface.value_offsets.iter();
            // Данные копии — не значение рисунка: их даёт массив копий.
            let skipped = 1 + usize::from(interface.instance_stride > 0);
            // Привязки текстур и массивов — из генератора: по порядку параметров (у вершинного
            // шейдера — со своего начала).
            let mut resource_bindings: Vec<u32> = interface
                .textures
                .iter()
                .map(|texture| texture.binding)
                .chain(interface.arrays.iter().map(|array| array.binding))
                .collect();
            resource_bindings.sort_unstable();
            let mut resources = resource_bindings.into_iter();
            // У пиксельного шейдера два последних параметра скрыты (скорости изменения
            // входа): их считает видеокарта.
            let hidden = if interface.stage == intermediate_representation::ShaderStage::Fragment {
                2
            } else {
                0
            };
            let declared = function.parameters.len().saturating_sub(hidden);
            for parameter in function.parameters[..declared].iter().skip(skipped) {
                let parameter_type = function.value_type(*parameter);
                let structure = match parameter_type {
                    IrType::Struct(id) => Some(*id),
                    _ => None,
                };
                let name = structure.map(|id| module.structs[id.0].name.as_str());
                if matches!(name, Some("GpuTexture" | "GpuTextureFloat" | "GpuArray")) {
                    let Some(binding) = resources.next() else {
                        return Err(format!(
                            "shader `{}`: more textures and arrays than the video card expects",
                            interface.name
                        ));
                    };
                    binding_end = binding_end.max(binding as usize + 1);
                    if let (Some("GpuArray"), Some(id)) = (name, structure) {
                        let IrType::Array(element) = &module.structs[id.0].fields[1].1 else {
                            return Err("`GpuArray` without its items".to_string());
                        };
                        parameters.push(ParameterPlan::Array {
                            binding: binding as usize,
                            items_offset: layout.structs[id.0].field_offsets[1],
                            element_size: layout.layout_of(element).size,
                            is_written: false,
                        });
                        continue;
                    }
                    let Some(fields) = texture_fields else {
                        return Err("`GpuTexture` is not in the program".to_string());
                    };
                    let sampling = interface
                        .textures
                        .iter()
                        .find(|texture| texture.binding == binding)
                        .map(|texture| texture.sampling)
                        .unwrap_or_default();
                    parameters.push(ParameterPlan::Texture {
                        binding: binding as usize,
                        width_offset: fields.width,
                        height_offset: fields.height,
                        texels_offset: fields.points,
                        is_written: false,
                        is_float: name == Some("GpuTextureFloat"),
                        sampling,
                        levels_offset: fields.levels,
                        srgb_offset: if name == Some("GpuTextureFloat") {
                            None
                        } else {
                            fields.srgb
                        },
                    });
                } else {
                    let Some(push_offset) = values.next() else {
                        return Err(format!(
                            "shader `{}`: more values than the video card expects",
                            interface.name
                        ));
                    };
                    parameters.push(ParameterPlan::Value {
                        push_offset: *push_offset,
                        size: layout.layout_of(parameter_type).size,
                        is_boolean: *parameter_type == IrType::Boolean,
                    });
                }
            }
            let (blending, faces) = fragment_settings
                .iter()
                .find(|(name, _, _)| *name == interface.name)
                .map_or((Blending::Replace, Faces::Both), |(_, blending, faces)| {
                    (*blending, *faces)
                });
            shaders.insert(
                function_index,
                ShaderPlan {
                    name: interface.name.clone(),
                    items_offset,
                    blending,
                    faces,
                    parameters,
                    binding_end,
                },
            );
        }
        let mut kernels = HashMap::new();
        for interface in &program.kernels {
            let Some(function_index) = module
                .functions
                .iter()
                .position(|function| function.name == interface.name)
            else {
                return Err(format!("kernel `{}` is not in the program", interface.name));
            };
            let function = &module.functions[function_index];
            let mut parameters = Vec::new();
            let mut binding = 0usize;
            let mut values = interface.value_offsets.iter();
            for parameter in function.parameters.iter().skip(1) {
                let parameter_type = function.value_type(*parameter);
                let (structure, through_pointer) = match parameter_type {
                    IrType::Struct(id) => (Some(*id), false),
                    IrType::Pointer(pointee) => match pointee.as_ref() {
                        IrType::Struct(id) => (Some(*id), true),
                        _ => (None, true),
                    },
                    _ => (None, false),
                };
                let name = structure.map(|id| module.structs[id.0].name.as_str());
                match (name, structure) {
                    (Some("GpuArray" | "GpuArrayAtomic"), Some(id)) => {
                        let IrType::Array(element) = &module.structs[id.0].fields[1].1 else {
                            return Err("`GpuArray` without its items".to_string());
                        };
                        let is_written = interface
                            .arrays
                            .iter()
                            .find(|array| array.binding as usize == binding)
                            .is_some_and(|array| array.is_written);
                        parameters.push(ParameterPlan::Array {
                            binding,
                            items_offset: layout.structs[id.0].field_offsets[1],
                            element_size: layout.layout_of(element).size,
                            is_written: is_written || through_pointer,
                        });
                        binding += 1;
                    }
                    (Some(texture_name @ ("GpuTexture" | "GpuTextureFloat")), Some(id)) => {
                        let offsets = &layout.structs[id.0].field_offsets;
                        let found = interface
                            .textures
                            .iter()
                            .find(|texture| texture.binding as usize == binding);
                        parameters.push(ParameterPlan::Texture {
                            binding,
                            width_offset: offsets[1],
                            height_offset: offsets[2],
                            texels_offset: offsets[3],
                            is_written: found.is_some_and(|texture| texture.is_written),
                            is_float: texture_name == "GpuTextureFloat",
                            sampling: found.map(|texture| texture.sampling).unwrap_or_default(),
                            levels_offset: offsets.get(4).copied(),
                            srgb_offset: if texture_name == "GpuTexture" {
                                offsets.get(5).copied()
                            } else {
                                None
                            },
                        });
                        binding += 1;
                    }
                    _ => {
                        let Some(push_offset) = values.next() else {
                            return Err(format!(
                                "kernel `{}`: more values than the video card expects",
                                interface.name
                            ));
                        };
                        parameters.push(ParameterPlan::Value {
                            push_offset: *push_offset,
                            size: layout.layout_of(parameter_type).size,
                            is_boolean: *parameter_type == IrType::Boolean,
                        });
                    }
                }
            }
            kernels.insert(
                function_index,
                KernelPlan {
                    name: interface.name.clone(),
                    push_constant_size: interface.push_constant_size,
                    parameters,
                    binding_count: binding,
                    srgb_mask_offset: interface.srgb_mask_offset,
                },
            );
        }
        Ok(GpuSetup {
            program,
            kernels,
            shaders,
            texture_fields,
            depth_fields,
        })
    }

    /// Байты плана (для готовой программы).
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        image::encode(self)
    }

    /// План из байтов `encode`.
    pub fn decode(bytes: &[u8]) -> Result<GpuSetup, String> {
        image::decode(bytes)
    }
}

impl GpuRunner {
    /// Связывает модуль SPIR-V программы с её функциями IR (ядра и шейдеры — по полным
    /// именам) и открывает выполнение на видеокарте `device`. `fragment_settings` —
    /// смешивание и стороны пиксельных шейдеров по именам.
    pub fn new(
        device: GpuDevice,
        program: GpuProgram,
        module: &Module,
        fragment_settings: &[(String, Blending, Faces)],
    ) -> Result<GpuRunner, String> {
        Ok(GpuRunner::with_setup(
            device,
            GpuSetup::new(program, module, fragment_settings)?,
        ))
    }

    /// Выполнение на видеокарте `device` по готовому плану (`GpuSetup`).
    pub fn with_setup(device: GpuDevice, setup: GpuSetup) -> GpuRunner {
        GpuRunner {
            device,
            failed: false,
            program: setup.program,
            kernels: setup.kernels,
            shaders: setup.shaders,
            texture_fields: setup.texture_fields,
            depth_fields: setup.depth_fields,
            presenter: None,
            present_failed: false,
        }
    }

    /// Имя видеокарты.
    pub fn device_name(&self) -> &str {
        self.device.name()
    }

    /// Запуск ядра; `Ok(None)` — без ловушки.
    ///
    /// # Safety
    ///
    /// `addresses` — по адресу на аргумент ядра после `GpuThread`, как их кладёт машинный
    /// код: память программы с раскладкой `DataLayout`, живая на время вызова.
    #[allow(unsafe_code)]
    unsafe fn run(
        &self,
        kernel: usize,
        counts: [u32; 3],
        addresses: *const *const u8,
    ) -> Result<Option<GpuTrap>, String> {
        let Some(plan) = self.kernels.get(&kernel) else {
            return Err(format!(
                "function {kernel} is not a kernel of the video card"
            ));
        };
        let mut buffers = vec![Vec::new(); plan.binding_count];
        let mut images = Vec::new();
        let mut push = vec![0u8; plan.push_constant_size.max(12) as usize];
        for (axis, count) in counts.iter().enumerate() {
            push[axis * 4..axis * 4 + 4].copy_from_slice(&count.to_le_bytes());
        }
        // Где лежат байты каждой привязки в памяти программы (для обратного копирования).
        let mut write_back: Vec<(usize, *mut u8)> = Vec::new();
        let mut shared = Vec::new();
        // Слово sRGB записываемых текстур: бит — по порядку `exclusive`-текстур `GpuTexture`.
        let mut srgb_mask = 0u32;
        let mut srgb_bit = 0u32;
        for (position, parameter) in plan.parameters.iter().enumerate() {
            // SAFETY: таблица адресов — по одному на параметр (см. `# Safety`).
            let address = unsafe { *addresses.add(position) };
            match *parameter {
                ParameterPlan::Array {
                    binding,
                    items_offset,
                    element_size,
                    is_written,
                } => {
                    // SAFETY: массив в памяти — адрес элементов и их число (`machine_code`).
                    let (data, count) = unsafe { array_parts(address.add(items_offset as usize)) };
                    let length = count as usize * element_size as usize;
                    // Массив в общей памяти — привязка без копирования.
                    if let Some((memory, offset)) = shared_memory_of(data, length)
                        && offset % gpu_device::SHARED_OFFSET_ALIGNMENT == 0
                        && length > 0
                    {
                        shared.push(SharedBinding {
                            binding: binding as u32,
                            memory,
                            offset,
                            length: length as u64,
                        });
                        continue;
                    }
                    // SAFETY: элементы массива программы — `length` байтов по адресу `data`.
                    buffers[binding] = unsafe { std::slice::from_raw_parts(data, length) }.to_vec();
                    if is_written {
                        write_back.push((binding, data.cast_mut()));
                    }
                }
                ParameterPlan::Texture {
                    binding,
                    width_offset,
                    height_offset,
                    texels_offset,
                    is_written,
                    is_float,
                    sampling,
                    levels_offset,
                    srgb_offset,
                } => {
                    // SAFETY: отметка sRGB и число уровней структуры текстуры.
                    let srgb = unsafe { srgb_flag(address, srgb_offset) };
                    let levels = unsafe { level_count(address, levels_offset) };
                    if is_written && !is_float {
                        if srgb {
                            srgb_mask |= 1 << srgb_bit;
                        }
                        srgb_bit += 1;
                    }
                    // SAFETY: поля структуры `GpuTexture` по смещениям раскладки.
                    let (width, height, data, count) = unsafe {
                        let width = address
                            .add(width_offset as usize)
                            .cast::<u32>()
                            .read_unaligned();
                        let height = address
                            .add(height_offset as usize)
                            .cast::<u32>()
                            .read_unaligned();
                        let (data, count) = array_parts(address.add(texels_offset as usize));
                        (width, height, data, count)
                    };
                    let length = count as usize * if is_float { 16 } else { 4 };
                    images.push(ImageSize {
                        binding: binding as u32,
                        width,
                        height,
                        float: is_float,
                        sampling,
                        srgb,
                        levels,
                    });
                    // Текстура в общей памяти: её точки копирует видеокарта.
                    if let Some(span) = shared_span_of(data, length) {
                        shared.push(SharedBinding {
                            binding: binding as u32,
                            memory: span.memory,
                            offset: span.offset,
                            length: span.length,
                        });
                        continue;
                    }
                    // SAFETY: точки текстуры — `count` чисел `uint32` по адресу `data`.
                    buffers[binding] = unsafe { std::slice::from_raw_parts(data, length) }.to_vec();
                    if is_written {
                        write_back.push((binding, data.cast_mut()));
                    }
                }
                ParameterPlan::Value {
                    push_offset,
                    size,
                    is_boolean,
                } => {
                    // SAFETY: значение по адресу таблицы (`size` байтов или `boolean`).
                    unsafe { write_value(&mut push, push_offset, size, is_boolean, address) };
                }
            }
        }
        if let Some(offset) = plan.srgb_mask_offset {
            let offset = offset as usize;
            push[offset..offset + 4].copy_from_slice(&srgb_mask.to_le_bytes());
        }
        let trap = self.device.run_kernel_sharing(
            &self.program,
            Dispatch {
                kernel: &plan.name,
                threads: counts,
                buffers: &mut buffers,
                images: &images,
                push_constants: &push,
            },
            &shared,
        )?;
        for (binding, destination) in write_back {
            let bytes = &buffers[binding];
            // SAFETY: те же байты массива или текстуры программы, что прочитаны выше; их
            // никто не меняет, пока машинный код ждёт этого вызова.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), destination, bytes.len()) };
        }
        Ok(trap)
    }
}

impl GpuRunner {
    /// Рисование; `Ok(None)` — без ловушки.
    ///
    /// # Safety
    ///
    /// `addresses` — вершины, цель, буфер глубины (если `has_depth`), затем значения
    /// вершинного и пиксельного шейдеров, как их кладёт машинный код (`GPU_DRAW_NAME`).
    #[allow(unsafe_code)]
    unsafe fn draw(
        &self,
        vertex: usize,
        fragment: usize,
        (has_depth, float_target, indexed): (bool, bool, bool),
        addresses: *const *const u8,
    ) -> Result<Option<GpuTrap>, String> {
        let (Some(vertex_plan), Some(fragment_plan)) =
            (self.shaders.get(&vertex), self.shaders.get(&fragment))
        else {
            return Err("the shaders are not in the video card module".to_string());
        };
        let Some(texture_fields) = self.texture_fields else {
            return Err("`GpuTexture` is not in the program".to_string());
        };
        // SAFETY: таблица адресов по `# Safety`.
        let address = |position: usize| unsafe { *addresses.add(position) };
        let vertex_interface = self
            .program
            .shaders
            .iter()
            .find(|shader| shader.name == vertex_plan.name)
            .ok_or("no vertex shader interface")?;
        // Вершины.
        // SAFETY: `GpuArray` в памяти программы; массив — адрес элементов и число.
        let (vertex_data, vertex_count) =
            unsafe { array_parts(address(0).add(vertex_plan.items_offset as usize)) };
        let vertex_bytes = vertex_count as usize * vertex_interface.input_stride as usize;
        let mut shared = SharedDrawing {
            vertices: shared_span_of(vertex_data, vertex_bytes),
            ..SharedDrawing::default()
        };
        let vertices: &[u8] = if shared.vertices.is_some() || vertex_bytes == 0 {
            &[]
        } else {
            // SAFETY: элементы массива вершин — `vertex_bytes` байтов.
            unsafe { std::slice::from_raw_parts(vertex_data, vertex_bytes) }
        };
        // Копии (`Gpu.DrawInstances`): массив после вершин.
        let instanced = vertex_interface.instance_stride > 0;
        let (instances, instance_count) = if instanced {
            // SAFETY: `GpuArray` копий в памяти программы (раскладка та же, что у вершин).
            let (data, count) =
                unsafe { array_parts(address(1).add(vertex_plan.items_offset as usize)) };
            let bytes = count as usize * vertex_interface.instance_stride as usize;
            shared.instances = shared_span_of(data, bytes);
            let instances: &[u8] = if shared.instances.is_some() || bytes == 0 {
                &[]
            } else {
                // SAFETY: элементы массива копий — `bytes` байтов.
                unsafe { std::slice::from_raw_parts(data, bytes) }
            };
            (instances, count as u32)
        } else {
            (&[][..], 1)
        };
        // Номера вершин (`Gpu.DrawIndexed…`): массив после вершин и копий.
        let index_position = 1 + usize::from(instanced);
        let indices = if indexed {
            // SAFETY: `GpuArray<uint32>` в памяти программы (раскладка та же, что у вершин).
            let (data, count) = unsafe {
                array_parts(address(index_position).add(vertex_plan.items_offset as usize))
            };
            let bytes = count as usize * 4;
            shared.indices = shared_span_of(data, bytes);
            let numbers: &[u8] = if shared.indices.is_some() || bytes == 0 {
                &[]
            } else {
                // SAFETY: элементы массива номеров — `bytes` байтов.
                unsafe { std::slice::from_raw_parts(data, bytes) }
            };
            Some((numbers, count as u32))
        } else {
            None
        };
        let target_position = index_position + usize::from(indexed);
        // Цель.
        // SAFETY: поля `GpuTexture` по смещениям раскладки.
        let (width, height, target_data, target_count) =
            unsafe { image_parts(address(target_position), texture_fields) };
        let pixel_count = width as usize * height as usize;
        // Рисование — в уровень 0 (уровни детализации лежат после него).
        if (target_count as usize) < pixel_count {
            return Err("the target texture has the wrong number of points".to_string());
        }
        let target_bytes = pixel_count * if float_target { 16 } else { 4 };
        // SAFETY: отметка sRGB цели (у дробной цели её нет).
        let srgb_target =
            !float_target && unsafe { srgb_flag(address(target_position), texture_fields.srgb) };
        shared.target = shared_span_of(target_data, target_bytes);
        let target: &mut [u8] = if shared.target.is_some() {
            &mut []
        } else {
            // SAFETY: точки цели — `target_bytes` байтов; их меняет только этот вызов.
            unsafe { std::slice::from_raw_parts_mut(target_data.cast_mut(), target_bytes) }
        };
        let mut next = target_position + 1;
        let depth = if has_depth {
            let Some(depth_fields) = self.depth_fields else {
                return Err("`GpuDepthBuffer` is not in the program".to_string());
            };
            // SAFETY: поля `GpuDepthBuffer` по смещениям раскладки.
            let (depth_width, depth_height, depth_data, depth_count) =
                unsafe { image_parts(address(next), depth_fields) };
            next += 1;
            if depth_width != width || depth_height != height || depth_count as usize != pixel_count
            {
                return Err("the depth buffer is not the size of the target".to_string());
            }
            shared.depth = shared_span_of(depth_data, pixel_count * 4);
            if shared.depth.is_some() {
                Some(&mut [][..])
            } else {
                // SAFETY: глубины — `pixel_count` чисел `float32`, выровненных как `f32`.
                Some(unsafe {
                    std::slice::from_raw_parts_mut(depth_data.cast::<f32>().cast_mut(), pixel_count)
                })
            }
        } else {
            None
        };
        // Значения шейдеров: константы (вершинный — с 0, пиксельный — с `shader_push_split`) и текстуры
        // пиксельного шейдера.
        let mut push = vec![0u8; self.program.shader_push_end.max(4) as usize];
        let mut textures = vec![Vec::new(); fragment_plan.binding_end.max(vertex_plan.binding_end)];
        let mut images = Vec::new();
        for plan in [vertex_plan, fragment_plan] {
            for parameter in &plan.parameters {
                let value_address = address(next);
                next += 1;
                match *parameter {
                    ParameterPlan::Value {
                        push_offset,
                        size,
                        is_boolean,
                    } => {
                        // SAFETY: значение по адресу таблицы (`size` байтов или `boolean`).
                        unsafe {
                            write_value(&mut push, push_offset, size, is_boolean, value_address)
                        };
                    }
                    ParameterPlan::Texture {
                        binding,
                        is_float,
                        sampling,
                        levels_offset,
                        srgb_offset,
                        ..
                    } => {
                        // SAFETY: `GpuTexture` в памяти программы (у дробной поля там же).
                        let (texture_width, texture_height, data, count) =
                            unsafe { image_parts(value_address, texture_fields) };
                        let length = count as usize * if is_float { 16 } else { 4 };
                        if let Some(span) = shared_span_of(data, length) {
                            shared.bindings.push(SharedBinding {
                                binding: binding as u32,
                                memory: span.memory,
                                offset: span.offset,
                                length: span.length,
                            });
                        } else {
                            // SAFETY: точки текстуры — `count` чисел `uint32`.
                            textures[binding] =
                                unsafe { std::slice::from_raw_parts(data, length) }.to_vec();
                        }
                        images.push(ImageSize {
                            binding: binding as u32,
                            width: texture_width,
                            height: texture_height,
                            float: is_float,
                            sampling,
                            // SAFETY: отметка sRGB и уровни той же структуры (если есть).
                            srgb: unsafe { srgb_flag(value_address, srgb_offset) },
                            levels: unsafe { level_count(value_address, levels_offset) },
                        });
                    }
                    ParameterPlan::Array {
                        binding,
                        items_offset,
                        element_size,
                        ..
                    } => {
                        // SAFETY: `GpuArray` в памяти программы: адрес элементов и их число.
                        let (data, count) =
                            unsafe { array_parts(value_address.add(items_offset as usize)) };
                        let length = count as usize * element_size as usize;
                        // Массив в общей памяти — привязка без копирования.
                        if let Some((memory, offset)) = shared_memory_of(data, length)
                            && offset.is_multiple_of(gpu_device::SHARED_OFFSET_ALIGNMENT)
                            && length > 0
                        {
                            shared.bindings.push(SharedBinding {
                                binding: binding as u32,
                                memory,
                                offset,
                                length: length as u64,
                            });
                        } else {
                            // SAFETY: элементы массива — `length` байтов по адресу `data`.
                            textures[binding] =
                                unsafe { std::slice::from_raw_parts(data, length) }.to_vec();
                        }
                    }
                }
            }
        }
        self.device.draw(
            &self.program,
            DrawCall {
                vertex_shader: &vertex_plan.name,
                fragment_shader: &fragment_plan.name,
                vertices,
                vertex_count: vertex_count as u32,
                instances,
                instance_count,
                indices,
                push_constants: &push,
                blending: fragment_plan.blending,
                faces: fragment_plan.faces,
                width,
                height,
                target,
                float_target,
                srgb_target,
                depth,
                buffers: &textures,
                images: &images,
                shared,
            },
        )
    }
}

/// Значение аргумента — в константы запуска (`boolean` — как `uint32`).
///
/// # Safety
///
/// По адресу — значение размером `size` (или один байт `boolean`).
#[allow(unsafe_code)]
unsafe fn write_value(
    push: &mut [u8],
    offset: u32,
    size: u64,
    is_boolean: bool,
    address: *const u8,
) {
    let start = offset as usize;
    if is_boolean {
        // SAFETY: см. `# Safety`.
        let value = u32::from(unsafe { address.read() } != 0);
        push[start..start + 4].copy_from_slice(&value.to_le_bytes());
    } else {
        // SAFETY: см. `# Safety`.
        let bytes = unsafe { std::slice::from_raw_parts(address, size as usize) };
        push[start..start + size as usize].copy_from_slice(bytes);
    }
}

/// Отметка sRGB текстуры `GpuTexture` по смещению `offset` (`None` — у вида её нет).
///
/// # Safety
///
/// `address` — структура `GpuTexture`, у которой по `offset` лежит `boolean`.
#[allow(unsafe_code)]
unsafe fn srgb_flag(address: *const u8, offset: Option<u64>) -> bool {
    // SAFETY: см. `# Safety`.
    offset.is_some_and(|offset| unsafe { address.add(offset as usize).read() } != 0)
}

/// Число уровней детализации текстуры (`None` — поля нет: один уровень).
///
/// # Safety
///
/// `address` — структура текстуры, у которой по `offset` лежит `uint32`.
#[allow(unsafe_code)]
unsafe fn level_count(address: *const u8, offset: Option<u64>) -> u32 {
    // SAFETY: см. `# Safety`.
    offset.map_or(1, |offset| unsafe {
        address.add(offset as usize).cast::<u32>().read_unaligned()
    })
}

/// Ширина, высота, адрес точек и их число у текстуры или буфера глубины в памяти.
///
/// # Safety
///
/// `address` — структура `GpuTexture` или `GpuDepthBuffer` с полями `fields`.
#[allow(unsafe_code)]
unsafe fn image_parts(address: *const u8, fields: ImageFields) -> (u32, u32, *const u8, u64) {
    // SAFETY: см. `# Safety`.
    unsafe {
        let width = address
            .add(fields.width as usize)
            .cast::<u32>()
            .read_unaligned();
        let height = address
            .add(fields.height as usize)
            .cast::<u32>()
            .read_unaligned();
        let (data, count) = array_parts(address.add(fields.points as usize));
        (width, height, data, count)
    }
}

/// Адрес элементов и их число у массива в памяти (`machine_code`: два слова по 8 байт).
///
/// # Safety
///
/// `address` — массив в памяти программы.
#[allow(unsafe_code)]
unsafe fn array_parts(address: *const u8) -> (*const u8, u64) {
    // SAFETY: см. `# Safety`.
    unsafe {
        let data = address.cast::<*const u8>().read_unaligned();
        let count = address.add(8).cast::<u64>().read_unaligned();
        (data, count)
    }
}

/// Видеокарта запуска (одна на процесс); `None` — ядра идут на процессоре.
fn runner() -> &'static Mutex<Option<GpuRunner>> {
    static RUNNER: OnceLock<Mutex<Option<GpuRunner>>> = OnceLock::new();
    RUNNER.get_or_init(|| Mutex::new(None))
}

/// Подключает видеокарту к машинному коду программы: дальше `Gpu.Run` выполняется на ней.
pub fn attach_gpu(gpu: GpuRunner) {
    // Запуски — без ожидания после каждого (`gpu_device::batch`); `FLICK_GPU_WAIT=1` — ждать
    // каждый (для сравнения и поиска ошибок).
    if std::env::var("FLICK_GPU_WAIT").is_ok_and(|value| value == "1") {
        let _ = gpu.device.set_deferred(false);
    } else if let Err(error) = gpu.device.set_deferred(true) {
        eprintln!("warning: the video card cannot work without waiting ({error})");
    }
    *runner().lock().unwrap_or_else(PoisonError::into_inner) = Some(gpu);
}

/// `Screen.Show` видеокартой: точки текстуры (`address`, `width × height` чисел) уже в её
/// общей памяти, поэтому кадр копируется и растягивается на ней и уходит в окно с
/// вертикальной синхронизацией. `None` — так показать нельзя (нет окна или видеокарты, точки
/// не в общей памяти, вывод не удался): показывает окно. `FLICK_SCREEN_OUTPUT=window` —
/// всегда окно (для сравнения).
pub(crate) fn present_frame(
    address: u64,
    width: u32,
    height: u32,
    srgb: bool,
) -> Option<Result<(), screen::ScreenError>> {
    if std::env::var("FLICK_SCREEN_OUTPUT").is_ok_and(|value| value == "window") {
        return None;
    }
    let (module, window) = screen::window_handles()?;
    gpu_device::measure(gpu_device::Spent::Shows, || {
        present_measured(address, width, height, srgb, module, window)
    })
}

fn present_measured(
    address: u64,
    width: u32,
    height: u32,
    srgb: bool,
    module: usize,
    window: usize,
) -> Option<Result<(), screen::ScreenError>> {
    let mut guard = runner().lock().unwrap_or_else(PoisonError::into_inner);
    let gpu = guard
        .as_mut()
        .filter(|gpu| !gpu.failed && !gpu.present_failed && gpu.device.can_present())?;
    let length = width as usize * height as usize * 4;
    let span = shared_span_of(address as *const u8, length)?;
    if gpu
        .presenter
        .as_ref()
        .is_some_and(|(owner, _)| *owner != window)
        && let Some((_, old)) = gpu.presenter.take()
    {
        gpu.device.destroy_presenter(old);
    }
    if gpu.presenter.is_none() {
        match gpu.device.create_presenter(module, window) {
            Ok(presenter) => gpu.presenter = Some((window, presenter)),
            Err(error) => {
                gpu.present_failed = true;
                eprintln!(
                    "screen: the video card cannot show frames ({error}); the window shows them"
                );
                return None;
            }
        }
    }
    let window_size = screen::client_size().unwrap_or((width, height));
    let (_, presenter) = gpu.presenter.as_mut()?;
    if let Err(error) = gpu
        .device
        .present(presenter, span, width, height, srgb, window_size)
    {
        if let Some((_, presenter)) = gpu.presenter.take() {
            gpu.device.destroy_presenter(presenter);
        }
        gpu.present_failed = true;
        eprintln!("screen: the video card stopped showing frames ({error}); the window shows them");
        return None;
    }
    stop_if_trapped(gpu);
    drop(guard);
    Some(screen::frame_shown_elsewhere(width, height))
}

/// Экран закрывается: вывод видеокартой — до окна.
pub(crate) fn forget_presenter() {
    let mut guard = runner().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(gpu) = guard.as_mut()
        && let Some((_, presenter)) = gpu.presenter.take()
    {
        gpu.device.destroy_presenter(presenter);
    }
}

/// Отключает видеокарту: ядра снова идут на процессоре (точки картинок, живущих у неё, —
/// обратно в память программы).
pub fn detach_gpu() {
    let mut guard = runner().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(gpu) = guard.as_ref() {
        if let Err(error) = gpu.device.finish_work() {
            eprintln!("warning: the video card failed at the end ({error})");
        }
        stop_if_trapped(gpu);
        gpu.device.flush_residents();
    }
    *guard = None;
}

impl GpuRunner {
    /// Видеокарта отказала: точки её картинок — обратно в память программы (что удастся),
    /// дальше всё делает процессор.
    fn fail(&mut self) {
        self.failed = true;
        self.device.flush_residents();
    }
}

// ----- Точки картинок, живущих в памяти видеокарты -----

/// Последнее обращение потока к точкам: те же точки обычно читаются и пишутся подряд
/// много раз, и ответ о них известен без замков.
struct LastAccess {
    data: usize,
    length: u64,
    /// Картинка этих точек; `None` — её не было, пока не создано новых картинок
    /// (`resident_generation`).
    state: Option<Arc<ResidentState>>,
    generation: u64,
    /// Видеокарта не мешала процессору (читать — 1, писать — 2), пока не занято новых
    /// участков общей памяти (`memory_use_generation`).
    memory_clear: u8,
    memory_generation: u64,
}

thread_local! {
    static LAST_ACCESS: RefCell<Option<LastAccess>> = const { RefCell::new(None) };
}

/// Что знает о точках флаг картинки без замков: `Some(ответ)` — делать больше нечего.
fn quick_answer(state: &ResidentState, mode: i32) -> Option<i8> {
    let flags = state.flags();
    if flags & ResidentState::GONE != 0 {
        return None;
    }
    if mode == HOST_ACCESS_CLEAR_DEPTH {
        state.mark_cleared();
        return Some(1);
    }
    if flags & (ResidentState::DEVICE_NEWER | ResidentState::CLEAR_PENDING) != 0 {
        return None;
    }
    if mode == HOST_ACCESS_WRITE && flags & ResidentState::HOST_NEWER == 0 {
        state.mark_host_newer();
    }
    Some(0)
}

const HOST_ACCESS_WRITE: i32 = 1;
const HOST_ACCESS_CLEAR_DEPTH: i32 = 2;

/// Чего процессору нужно от участка: 1 — читать, 2 — писать (заливка глубины — тоже
/// запись: если картинки нет, заливает процессор).
fn memory_need(mode: i32) -> u8 {
    if mode == 0 { 1 } else { 2 }
}

/// Процессор обращается к `length` байтам по адресу `data`: к точкам текстуры или буфера
/// глубины, к элементам `GpuArray` (`machine_code::GPU_HOST_ACCESS_NAME`, `HostAccess`:
/// 0 — чтение, 1 — запись, 2 — заливка глубины).
/// - Если видеокарта ещё работает с этой памятью (пачка в пути читает то, что процессор
///   хочет писать, или пишет то, что он хочет прочитать), процессор её дожидается.
/// - Если точки живут картинкой в памяти видеокарты и там новее, они сначала копируются в
///   память программы; запись отмечает, что новее теперь память.
///
/// Ответ 1 — только у заливки: её сделает видеокарта.
pub(crate) extern "C" fn flick_runtime_gpu_host_access(
    data: *const u8,
    length: u64,
    mode: i32,
) -> i8 {
    let memory_busy = gpu_device::memory_in_use();
    if !gpu_device::residents_exist() && !memory_busy {
        return 0;
    }
    let address = data as usize;
    let need = memory_need(mode);
    let known = LAST_ACCESS.with_borrow(|last| {
        let last = last
            .as_ref()
            .filter(|last| last.data == address && last.length == length)?;
        if memory_busy
            && (last.memory_clear < need
                || last.memory_generation != gpu_device::memory_use_generation())
        {
            return None;
        }
        match &last.state {
            Some(state) => quick_answer(state, mode),
            None => (last.generation == gpu_device::resident_generation()).then_some(0),
        }
    });
    if let Some(answer) = known {
        return answer;
    }
    gpu_device::measure(gpu_device::Spent::HostAccess, || {
        slow_host_access(data, length, mode, need)
    })
}

/// `flick_runtime_gpu_host_access`, когда ответа нет без замков.
fn slow_host_access(data: *const u8, length: u64, mode: i32, need: u8) -> i8 {
    let address = data as usize;
    let generation = gpu_device::resident_generation();
    let state = shared_span_of(data, length as usize).and_then(|span| {
        let guard = runner().lock().unwrap_or_else(PoisonError::into_inner);
        let gpu = guard.as_ref()?;
        if gpu.device.memory_conflict(span, need == 2) {
            if let Err(error) = gpu.device.finish_work() {
                eprintln!("warning: the video card failed while the processor waited ({error})");
            }
            stop_if_trapped(gpu);
        }
        let state = gpu.device.resident_state(span)?;
        if mode != HOST_ACCESS_CLEAR_DEPTH {
            if let Err(error) = gpu.device.download_resident(span) {
                eprintln!("warning: the points of a picture stayed on the video card ({error})");
            }
            stop_if_trapped(gpu);
        }
        Some(state)
    });
    let answer = state
        .as_deref()
        .and_then(|state| quick_answer(state, mode))
        .unwrap_or(0);
    // Поколение — после ожидания: занятое раньше уже свободно.
    let memory_generation = gpu_device::memory_use_generation();
    LAST_ACCESS.set(Some(LastAccess {
        data: address,
        length,
        state,
        generation,
        memory_clear: need,
        memory_generation,
    }));
    answer
}

/// Видеокарта остановилась (ловушка шейдера в сделанной пачке): программа останавливается
/// с той же причиной, что на процессоре.
fn stop_if_trapped(gpu: &GpuRunner) {
    if let Some(trap) = gpu.device.take_trap() {
        let reason = runtime_trap(trap);
        eprintln!(
            "the program stopped: {} (on the video card, thread {})",
            reason.message(),
            trap.thread
        );
        std::process::exit(crate::TRAP_EXIT_CODE)
    }
}

/// Точки кадра — в памяти программы перед тем, как их покажет окно.
pub(crate) fn read_points(data: *const u8, length: u64) {
    flick_runtime_gpu_host_access(data, length, 0);
}

/// Код ловушки видеокарты → остановка программы с той же причиной, что на процессоре.
fn runtime_trap(trap: GpuTrap) -> RuntimeTrap {
    use gpu_code::trap_codes;
    match trap.code {
        trap_codes::OVERFLOW => RuntimeTrap::Overflow,
        trap_codes::DIVISION_BY_ZERO => RuntimeTrap::DivisionByZero,
        trap_codes::SHIFT_TOO_LARGE => RuntimeTrap::ShiftTooLarge,
        trap_codes::INDEX_OUT_OF_BOUNDS => RuntimeTrap::IndexOutOfBounds,
        trap_codes::ITERATION_LIMIT_EXCEEDED => RuntimeTrap::IterationLimitExceeded,
        trap_codes::POINT_OUTSIDE_TEXTURE => RuntimeTrap::PointOutsideTexture,
        _ => RuntimeTrap::UnreachableReached,
    }
}

/// `Gpu.Run` из машинного кода: 1 — выполнено на видеокарте, 0 — выполнить на процессоре.
#[allow(unsafe_code)]
pub(crate) extern "C" fn flick_runtime_gpu_run(
    kernel: i64,
    count_x: i32,
    count_y: i32,
    count_z: i32,
    addresses: *const *const u8,
) -> i8 {
    gpu_device::measure(gpu_device::Spent::Kernels, || {
        run_kernel_measured(kernel, count_x, count_y, count_z, addresses)
    })
}

#[allow(unsafe_code)]
fn run_kernel_measured(
    kernel: i64,
    count_x: i32,
    count_y: i32,
    count_z: i32,
    addresses: *const *const u8,
) -> i8 {
    let mut guard = runner().lock().unwrap_or_else(PoisonError::into_inner);
    let Some(gpu) = guard.as_mut().filter(|gpu| !gpu.failed) else {
        return 0;
    };
    let counts = [count_x as u32, count_y as u32, count_z as u32];
    // SAFETY: машинный код кладёт таблицу адресов аргументов ядра (`GPU_RUN_NAME`).
    match unsafe { gpu.run(kernel as usize, counts, addresses) } {
        Ok(None) => {
            stop_if_trapped(gpu);
            1
        }
        Ok(Some(trap)) => {
            let reason = runtime_trap(trap);
            eprintln!(
                "the program stopped: {} (on the video card, thread {})",
                reason.message(),
                trap.thread
            );
            std::process::exit(crate::TRAP_EXIT_CODE)
        }
        Err(error) => {
            eprintln!(
                "warning: the video card failed ({error}); kernels run on the processor from now on"
            );
            gpu.fail();
            0
        }
    }
}

/// `Gpu.Draw` из машинного кода: 1 — нарисовано на видеокарте, 0 — рисовать на процессоре.
#[allow(unsafe_code)]
pub(crate) extern "C" fn flick_runtime_gpu_draw(
    vertex: i64,
    fragment: i64,
    settings: i8,
    addresses: *const *const u8,
) -> i8 {
    gpu_device::measure(gpu_device::Spent::Draws, || {
        draw_measured(vertex, fragment, settings, addresses)
    })
}

#[allow(unsafe_code)]
fn draw_measured(vertex: i64, fragment: i64, settings: i8, addresses: *const *const u8) -> i8 {
    let mut guard = runner().lock().unwrap_or_else(PoisonError::into_inner);
    let Some(gpu) = guard.as_mut().filter(|gpu| !gpu.failed) else {
        return 0;
    };
    // SAFETY: машинный код кладёт таблицу адресов аргументов рисования (`GPU_DRAW_NAME`).
    match unsafe {
        gpu.draw(
            vertex as usize,
            fragment as usize,
            (settings & 1 != 0, settings & 2 != 0, settings & 4 != 0),
            addresses,
        )
    } {
        Ok(None) => {
            stop_if_trapped(gpu);
            1
        }
        // Номер вершины за концом вершин: рисует процессор — и останавливается на нём с
        // местом в коде.
        Ok(Some(trap)) if trap.thread == gpu_device::REJECTED_INDICES => 0,
        Ok(Some(trap)) => {
            let reason = runtime_trap(trap);
            eprintln!(
                "the program stopped: {} (in a shader on the video card)",
                reason.message()
            );
            std::process::exit(crate::TRAP_EXIT_CODE)
        }
        Err(error) => {
            eprintln!(
                "warning: the video card failed ({error}); kernels and drawing run on the processor from now on"
            );
            gpu.fail();
            0
        }
    }
}

// ----- Общая память: регионы `GpuArray` -----

/// Регион в общей памяти видеокарты: заголовок для машинного кода и номер памяти.
struct SharedRegion {
    header: Box<[u64; 3]>,
    memory: u64,
    start: usize,
    size: usize,
}

/// Регионы в общей памяти по адресу заголовка.
fn shared_regions() -> &'static Mutex<HashMap<usize, SharedRegion>> {
    static REGIONS: OnceLock<Mutex<HashMap<usize, SharedRegion>>> = OnceLock::new();
    REGIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Номер общей памяти и смещение в ней, если `length` байтов от `data` лежат в регионе
/// общей памяти.
fn shared_memory_of(data: *const u8, length: usize) -> Option<(u64, u64)> {
    let address = data as usize;
    let regions = shared_regions()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    regions
        .values()
        .find(|region| address >= region.start && address + length <= region.start + region.size)
        .map(|region| (region.memory, (address - region.start) as u64))
}

/// Байты в общей памяти (смещение кратно 4 — так их может копировать видеокарта).
fn shared_span_of(data: *const u8, length: usize) -> Option<SharedSpan> {
    let (memory, offset) = shared_memory_of(data, length)?;
    (length > 0 && offset.is_multiple_of(4)).then_some(SharedSpan {
        memory,
        offset,
        length: length as u64,
    })
}

/// Регион `GpuArray`, `GpuTexture` или `GpuDepthBuffer`
/// (`machine_code::GPU_REGION_CREATE_NAME`): в общей памяти, если
/// программа подключена к видеокарте, иначе — обычный.
pub(crate) extern "C" fn flick_runtime_gpu_region_create(capacity: u64) -> *mut u64 {
    let guard = runner().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(gpu) = guard.as_ref().filter(|gpu| !gpu.failed)
        && let Ok(memory) = gpu.device.allocate_shared(capacity)
    {
        let mut header = Box::new([memory.address as u64, 0, capacity]);
        let address = header.as_mut_ptr();
        shared_regions()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                address as usize,
                SharedRegion {
                    header,
                    memory: memory.id,
                    start: memory.address as usize,
                    size: memory.size as usize,
                },
            );
        return address;
    }
    drop(guard);
    crate::flick_runtime_region_create(capacity)
}

/// Освобождает регион общей памяти; `false` — это не он.
pub(crate) fn release_shared_region(header: *mut u64) -> bool {
    let region = shared_regions()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&(header as usize));
    let Some(region) = region else {
        return false;
    };
    drop(region.header);
    if let Some(gpu) = runner()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        gpu.device.release_shared(region.memory);
    }
    true
}
