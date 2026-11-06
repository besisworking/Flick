//! Запуск кода Flick на настоящей видеокарте через Vulkan.
//!
//! Драйвер Vulkan загружается во время работы (`vulkan-1.dll` в Windows, `libvulkan.so.1` в
//! Linux), поэтому компилятор собирается и работает и там, где Vulkan нет: тогда
//! `GpuDevice::open` отвечает ошибкой, и проверки идут только на исполнителе SPIR-V.
//!
//! Запуск ядра — те же `Dispatch` и ответ, что у `gpu_code::simulator`: проверки сравнивают
//! видеокарту с исполнителем и с процессором одной и той же записью.

mod drawing;
mod library;
mod present;
mod resident;
mod textures;
pub mod vulkan;

pub use drawing::{Blending, DrawCall, Faces};

use std::ffi::{CString, c_void};

use gpu_code::simulator::{Dispatch, GpuTrap};
use gpu_code::{GpuProgram, KernelInterface};

use vulkan::{Functions, Handle, NonDispatchable, structure};

pub use present::{PresentOutcome, Presenter};
pub use resident::{ResidentState, resident_generation, residents_exist};

/// Открытая видеокарта: экземпляр Vulkan, устройство и очередь вычислений.
pub struct GpuDevice {
    functions: Functions,
    instance: Handle,
    device: Handle,
    queue: Handle,
    queue_family: u32,
    memory: vulkan::PhysicalDeviceMemoryProperties,
    name: String,
    /// Сколько байтов констант запуска и рисунка даёт видеокарта (`maxPushConstantsSize`,
    /// Vulkan обещает не меньше 128).
    push_constant_limit: u32,
    /// Чего не хватает видеокарте, чтобы шейдеры записывали ловушки (`None` — всё есть).
    missing_shader_writes: Option<String>,
    /// Умеет ли видеокарта считать дробные строго (`±0`, NaN, бесконечности):
    /// `shaderSignedZeroInfNanPreserveFloat32`. Без этого код Flick на ней не запускается.
    keeps_float_rules: bool,
    /// Общая память (`allocate_shared`): видна и процессору, и видеокарте, живёт до
    /// `release_shared` или до закрытия видеокарты.
    shared: std::sync::Mutex<std::collections::HashMap<u64, SharedAllocation>>,
    next_shared: std::sync::atomic::AtomicU64,
    /// Собранные конвейеры ядер и рисования.
    pipelines: std::sync::Mutex<std::collections::HashMap<PipelineKey, CachedPipeline>>,
    /// Запас буферов и картинок прошлых запусков: следующий запуск берёт готовые того же
    /// размера вместо нового выделения памяти (оно у драйвера дорогое — в Windows это доли
    /// миллисекунды, а игра рисует каждый кадр).
    spare_buffers: std::sync::Mutex<Vec<Buffer>>,
    spare_images: std::sync::Mutex<Vec<drawing::Image>>,
    /// Картинки текстур и буферов глубины, живущие в памяти видеокарты (`resident`).
    residents: std::sync::Mutex<resident::Residents>,
    /// Выбранная видеокарта (для вывода на экран).
    physical: Handle,
    /// Функции вывода на экран: `None` — драйвер не умеет выводить в окно (нет расширений).
    present_functions: Option<vulkan::PresentFunctions>,
}

/// Готовый конвейер: собирать его заново на каждый запуск дорого (драйвер компилирует
/// SPIR-V), поэтому видеокарта хранит собранные до своего закрытия.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum PipelineKey {
    Kernel {
        program: u64,
        name: String,
        bindings: Vec<(u32, u32)>,
    },
    Graphics {
        program: u64,
        vertex: String,
        fragment: String,
        blending: Blending,
        faces: Faces,
        has_depth: bool,
        float_target: bool,
        srgb_target: bool,
        width: u32,
        height: u32,
        bindings: Vec<(u32, u32)>,
    },
}

/// Раскладки наборов, раскладка конвейера и сам конвейер.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CachedPipeline {
    pub(crate) set_layouts: [NonDispatchable; 2],
    pub(crate) layout: NonDispatchable,
    pub(crate) pipeline: NonDispatchable,
}

/// Отпечаток модуля SPIR-V (FNV-1a по словам): ключ готовых конвейеров.
pub(crate) fn program_hash(words: &[u32]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for word in words {
        hash = (hash ^ u64::from(*word)).wrapping_mul(0x0100_0000_01b3);
    }
    hash ^ words.len() as u64
}

/// Буфер общей памяти и его память.
struct SharedAllocation {
    buffer: NonDispatchable,
    memory: NonDispatchable,
    /// Где память видна процессору.
    address: usize,
}

/// Общая память: процессор пишет и читает её по `address`, видеокарта получает её как
/// буфер хранения без копирования (`SharedBinding`).
#[derive(Debug, Clone, Copy)]
pub struct SharedMemory {
    pub id: u64,
    pub address: *mut u8,
    pub size: u64,
}

// Адрес — память видеокарты, отображённая на всё время жизни; переносить его безопасно.
unsafe impl Send for SharedMemory {}

/// Привязка массива или текстуры к общей памяти: `length` байтов от `offset` (у массива —
/// кратно 256, у текстуры — кратно 4). Текстура не может быть картинкой прямо в общей памяти
/// (у картинок видеокарты своё расположение точек), поэтому её точки копируются в картинку
/// и обратно на самой видеокарте — процессор их не копирует.
#[derive(Debug, Clone, Copy)]
pub struct SharedBinding {
    pub binding: u32,
    pub memory: u64,
    pub offset: u64,
    pub length: u64,
}

/// Байты в общей памяти: номер памяти, смещение и длина.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharedSpan {
    pub memory: u64,
    pub offset: u64,
    pub length: u64,
}

/// Что из рисования уже лежит в общей памяти (остальное приходит байтами в `DrawCall`):
/// вершины привязываются как есть, цель, глубина и текстуры копируются в картинки и обратно
/// на видеокарте.
#[derive(Debug, Clone, Default)]
pub struct SharedDrawing {
    pub vertices: Option<SharedSpan>,
    /// Данные копий (`Gpu.DrawInstances`).
    pub instances: Option<SharedSpan>,
    pub target: Option<SharedSpan>,
    pub depth: Option<SharedSpan>,
    /// Текстуры и массивы шейдеров по привязкам набора 0.
    pub bindings: Vec<SharedBinding>,
}

/// Наибольшее требование Vulkan к выравниванию начала привязки буфера хранения
/// (`minStorageBufferOffsetAlignment`).
pub const SHARED_OFFSET_ALIGNMENT: u64 = 256;

// Видеокарта используется из одного потока за раз (`&mut` не нужен: запуски независимы).
unsafe impl Send for GpuDevice {}

impl GpuDevice {
    /// Открывает видеокарту: дискретную, если есть, иначе первую с очередью вычислений.
    /// Номер другой — в переменной окружения `FLICK_GPU` (по списку `vkEnumeratePhysicalDevices`).
    pub fn open() -> Result<GpuDevice, String> {
        let (get_instance_proc_address, create_instance) = library::load()?;
        let application_name = c"Flick";
        let application = vulkan::ApplicationInfo {
            sType: structure::APPLICATION_INFO,
            pNext: std::ptr::null(),
            pApplicationName: application_name.as_ptr(),
            applicationVersion: 1,
            pEngineName: application_name.as_ptr(),
            engineVersion: 1,
            apiVersion: vulkan::API_VERSION_1_1,
        };
        // Вывод в окно Windows — расширения экземпляра; если драйвер их не знает, экземпляр
        // создаётся без них (вычисления и рисование в текстуры работают и так).
        let surface_extensions = [c"VK_KHR_surface".as_ptr(), c"VK_KHR_win32_surface".as_ptr()];
        let mut instance: Handle = std::ptr::null_mut();
        let mut has_surfaces = false;
        for with_surfaces in [cfg!(windows), false] {
            let instance_info = vulkan::InstanceCreateInfo {
                sType: structure::INSTANCE_CREATE_INFO,
                pNext: std::ptr::null(),
                flags: 0,
                pApplicationInfo: &application,
                enabledLayerCount: 0,
                ppEnabledLayerNames: std::ptr::null(),
                enabledExtensionCount: if with_surfaces { 2 } else { 0 },
                ppEnabledExtensionNames: surface_extensions.as_ptr(),
            };
            // SAFETY: структуры заполнены по спецификации, указатели живут до конца вызова.
            let result =
                unsafe { create_instance(&instance_info, std::ptr::null(), &mut instance) };
            if result == vulkan::SUCCESS {
                has_surfaces = with_surfaces;
                break;
            }
            if !with_surfaces {
                check(result, "vkCreateInstance")?;
            }
        }
        // SAFETY: функция и живой экземпляр — от того же драйвера.
        let functions = unsafe { Functions::load(get_instance_proc_address, instance) }?;
        let present_functions = if has_surfaces {
            // SAFETY: то же; расширения включены в этом экземпляре.
            unsafe { vulkan::PresentFunctions::load(get_instance_proc_address, instance) }.ok()
        } else {
            None
        };
        let mut opened = GpuDevice {
            functions,
            instance,
            device: std::ptr::null_mut(),
            queue: std::ptr::null_mut(),
            queue_family: 0,
            memory: vulkan::PhysicalDeviceMemoryProperties {
                memoryTypeCount: 0,
                memoryTypes: [vulkan::MemoryType::default(); 32],
                memoryHeapCount: 0,
                memoryHeaps: [vulkan::MemoryHeap::default(); 16],
            },
            name: String::new(),
            push_constant_limit: 128,
            missing_shader_writes: None,
            keeps_float_rules: false,
            shared: std::sync::Mutex::new(std::collections::HashMap::new()),
            next_shared: std::sync::atomic::AtomicU64::new(1),
            pipelines: std::sync::Mutex::new(std::collections::HashMap::new()),
            spare_buffers: std::sync::Mutex::new(Vec::new()),
            spare_images: std::sync::Mutex::new(Vec::new()),
            residents: std::sync::Mutex::new(std::collections::HashMap::new()),
            physical: std::ptr::null_mut(),
            present_functions,
        };
        opened.choose_device()?;
        Ok(opened)
    }

    /// Имя видеокарты и её вид («discrete», «integrated»…).
    pub fn name(&self) -> &str {
        &self.name
    }

    fn choose_device(&mut self) -> Result<(), String> {
        let functions = &self.functions;
        let mut count = 0;
        // SAFETY: сначала число, затем сами описатели — обычный порядок Vulkan.
        check(
            unsafe {
                (functions.EnumeratePhysicalDevices)(
                    self.instance,
                    &mut count,
                    std::ptr::null_mut(),
                )
            },
            "vkEnumeratePhysicalDevices",
        )?;
        let mut devices = vec![std::ptr::null_mut(); count as usize];
        check(
            unsafe {
                (functions.EnumeratePhysicalDevices)(
                    self.instance,
                    &mut count,
                    devices.as_mut_ptr(),
                )
            },
            "vkEnumeratePhysicalDevices",
        )?;
        devices.truncate(count as usize);
        let wanted: Option<usize> = std::env::var("FLICK_GPU")
            .ok()
            .and_then(|text| text.trim().parse().ok());
        let mut candidates = Vec::new();
        for (number, &physical) in devices.iter().enumerate() {
            // Свойства — большая структура; нужны первые поля: версия, вид, имя.
            let mut properties = [0u64; 128];
            // SAFETY: 1024 байта больше `VkPhysicalDeviceProperties` (824 байта).
            unsafe {
                (functions.GetPhysicalDeviceProperties)(physical, properties.as_mut_ptr().cast())
            };
            let bytes: &[u8] = bytemuck_bytes(&properties);
            let device_type = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            let name_bytes = &bytes[20..276];
            let end = name_bytes
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(name_bytes.len());
            let name = String::from_utf8_lossy(&name_bytes[..end]).into_owned();
            // Ограничения (`VkPhysicalDeviceLimits`) — с байта 296; `maxPushConstantsSize` —
            // девятое число в них.
            let push_limit =
                u32::from_le_bytes([bytes[328], bytes[329], bytes[330], bytes[331]]).max(128);
            let mut family_count = 0;
            unsafe {
                (functions.GetPhysicalDeviceQueueFamilyProperties)(
                    physical,
                    &mut family_count,
                    std::ptr::null_mut(),
                )
            };
            let mut families =
                vec![vulkan::QueueFamilyProperties::default(); family_count as usize];
            unsafe {
                (functions.GetPhysicalDeviceQueueFamilyProperties)(
                    physical,
                    &mut family_count,
                    families.as_mut_ptr(),
                )
            };
            // Очередь, которая умеет и рисовать, и считать: она нужна для обоих видов работы.
            let Some(family) = families.iter().position(|family| {
                family.queueFlags & (vulkan::QUEUE_COMPUTE | vulkan::QUEUE_GRAPHICS)
                    == vulkan::QUEUE_COMPUTE | vulkan::QUEUE_GRAPHICS
            }) else {
                continue;
            };
            candidates.push((
                number,
                physical,
                device_type,
                name,
                family as u32,
                push_limit,
            ));
        }
        let chosen = match wanted {
            Some(number) => candidates.iter().find(|candidate| candidate.0 == number),
            // Дискретная (2), затем встроенная (1), затем любая.
            None => candidates
                .iter()
                .find(|candidate| candidate.2 == 2)
                .or_else(|| candidates.iter().find(|candidate| candidate.2 == 1))
                .or_else(|| candidates.first()),
        };
        let Some((_, physical, device_type, name, family, push_limit)) = chosen.cloned() else {
            return Err("there is no video card with a graphics and compute queue".to_string());
        };
        let kind = vulkan::DEVICE_TYPE_NAMES
            .get(device_type as usize)
            .copied()
            .unwrap_or("unknown");
        self.name = format!("{name} ({kind})");
        self.push_constant_limit = push_limit;
        unsafe { (functions.GetPhysicalDeviceMemoryProperties)(physical, &mut self.memory) };
        // Запись в буферы из вершинных и пиксельных шейдеров (ловушки) — возможности,
        // которые включаются при создании устройства.
        let mut supported = [0u32; vulkan::FEATURE_COUNT];
        unsafe { (functions.GetPhysicalDeviceFeatures)(physical, supported.as_mut_ptr()) };
        let mut enabled = [0u32; vulkan::FEATURE_COUNT];
        let mut missing = Vec::new();
        for (feature, name) in [
            (
                vulkan::FEATURE_VERTEX_PIPELINE_STORES_AND_ATOMICS,
                "vertexPipelineStoresAndAtomics",
            ),
            (
                vulkan::FEATURE_FRAGMENT_STORES_AND_ATOMICS,
                "fragmentStoresAndAtomics",
            ),
        ] {
            if supported[feature] != 0 {
                enabled[feature] = 1;
            } else {
                missing.push(name);
            }
        }
        if !missing.is_empty() {
            self.missing_shader_writes = Some(missing.join(", "));
        }
        // Строгие дробные: режим `SignedZeroInfNanPreserve` модулей Flick требует
        // `VK_KHR_shader_float_controls` (в Vulkan 1.2 — встроено) и его свойства.
        let float_controls_name = c"VK_KHR_shader_float_controls";
        let has_float_controls = device_has_extension(functions, physical, float_controls_name)?;
        let mut float_controls = [0u32; 32];
        float_controls[0] = vulkan::PHYSICAL_DEVICE_FLOAT_CONTROLS_PROPERTIES;
        let mut properties2 = [0u64; 128];
        properties2[0] = u64::from(vulkan::PHYSICAL_DEVICE_PROPERTIES_2);
        properties2[1] = float_controls.as_mut_ptr() as u64;
        // SAFETY: 1024 байта больше `VkPhysicalDeviceProperties2`; цепочка — одна структура
        // свойств дробных (128 байтов больше нужных 68).
        unsafe {
            (functions.GetPhysicalDeviceProperties2)(physical, properties2.as_mut_ptr().cast())
        };
        self.keeps_float_rules =
            float_controls[vulkan::SIGNED_ZERO_INF_NAN_PRESERVE_FLOAT32_WORD] != 0;
        // Цепочка кадров для окна — расширение устройства; без него вывод идёт через окно.
        let swapchain_name = c"VK_KHR_swapchain";
        let has_swapchain = self.present_functions.is_some()
            && device_has_extension(functions, physical, swapchain_name)?;
        let mut extension_names = Vec::new();
        if has_float_controls {
            extension_names.push(float_controls_name.as_ptr());
        }
        if has_swapchain {
            extension_names.push(swapchain_name.as_ptr());
        }
        let extension_count = extension_names.len() as u32;
        let priority = 1.0f32;
        let queue_info = vulkan::DeviceQueueCreateInfo {
            sType: structure::DEVICE_QUEUE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            queueFamilyIndex: family,
            queueCount: 1,
            pQueuePriorities: &priority,
        };
        let device_info = vulkan::DeviceCreateInfo {
            sType: structure::DEVICE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            queueCreateInfoCount: 1,
            pQueueCreateInfos: &queue_info,
            enabledLayerCount: 0,
            ppEnabledLayerNames: std::ptr::null(),
            enabledExtensionCount: extension_count,
            ppEnabledExtensionNames: extension_names.as_ptr(),
            pEnabledFeatures: enabled.as_ptr().cast(),
        };
        check(
            unsafe {
                (functions.CreateDevice)(physical, &device_info, std::ptr::null(), &mut self.device)
            },
            "vkCreateDevice",
        )?;
        unsafe { (functions.GetDeviceQueue)(self.device, family, 0, &mut self.queue) };
        self.queue_family = family;
        self.physical = physical;
        if !has_swapchain {
            self.present_functions = None;
        }
        Ok(())
    }

    /// Выполняет ядро на видеокарте: буферы — байты по привязкам набора 0 (меняются на
    /// месте), константы запуска, число потоков — как у исполнителя SPIR-V. Ответ — ловушка
    /// потока с наименьшим номером, если была.
    pub fn run_kernel(
        &self,
        program: &GpuProgram,
        dispatch: Dispatch,
    ) -> Result<Option<GpuTrap>, String> {
        self.run_kernel_sharing(program, dispatch, &[])
    }

    /// То же, но массивы привязок из `shared` берутся прямо из общей памяти: их байты в
    /// `dispatch.buffers` не нужны и не меняются — видеокарта пишет в саму память.
    pub fn run_kernel_sharing(
        &self,
        program: &GpuProgram,
        dispatch: Dispatch,
        shared: &[SharedBinding],
    ) -> Result<Option<GpuTrap>, String> {
        self.check_float_rules()?;
        let Some(kernel) = program
            .kernels
            .iter()
            .find(|kernel| kernel.name == dispatch.kernel)
        else {
            return Err(format!("there is no kernel `{}`", dispatch.kernel));
        };
        let mut run = Run::new(self);
        run.kernel(program, kernel, dispatch, shared)
    }

    /// Общая память на `size` байтов (не меньше 16), отображённая для процессора на всё
    /// время жизни: `Gpu.NewArray` кладёт сюда элементы, и ядро читает их без копирования.
    pub fn allocate_shared(&self, size: u64) -> Result<SharedMemory, String> {
        let functions = &self.functions;
        let size = size.max(16).next_multiple_of(16);
        let info = vulkan::BufferCreateInfo {
            sType: structure::BUFFER_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            size,
            usage: vulkan::BUFFER_USAGE_STORAGE
                | vulkan::BUFFER_USAGE_VERTEX
                | vulkan::BUFFER_USAGE_TRANSFER_SOURCE
                | vulkan::BUFFER_USAGE_TRANSFER_DESTINATION,
            sharingMode: 0,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: std::ptr::null(),
        };
        let mut buffer = 0;
        // SAFETY: структура заполнена по спецификации.
        check(
            unsafe { (functions.CreateBuffer)(self.device, &info, std::ptr::null(), &mut buffer) },
            "vkCreateBuffer",
        )?;
        let mut requirements = vulkan::MemoryRequirements::default();
        unsafe { (functions.GetBufferMemoryRequirements)(self.device, buffer, &mut requirements) };
        // Видная процессору и согласованная; кешируемая — если есть (быстрое чтение
        // процессором).
        let visible = vulkan::MEMORY_HOST_VISIBLE | vulkan::MEMORY_HOST_COHERENT;
        let Some(memory_type) = self
            .memory_type(
                requirements.memoryTypeBits,
                visible | vulkan::MEMORY_HOST_CACHED,
            )
            .or_else(|| self.memory_type(requirements.memoryTypeBits, visible))
        else {
            unsafe { (functions.DestroyBuffer)(self.device, buffer, std::ptr::null()) };
            return Err("the video card has no memory the processor can see".to_string());
        };
        let allocate = vulkan::MemoryAllocateInfo {
            sType: structure::MEMORY_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            allocationSize: requirements.size,
            memoryTypeIndex: memory_type,
        };
        let mut memory = 0;
        let mut mapped: *mut c_void = std::ptr::null_mut();
        let result = check(
            unsafe {
                (functions.AllocateMemory)(self.device, &allocate, std::ptr::null(), &mut memory)
            },
            "vkAllocateMemory",
        )
        .and_then(|()| {
            check(
                unsafe { (functions.BindBufferMemory)(self.device, buffer, memory, 0) },
                "vkBindBufferMemory",
            )
        })
        .and_then(|()| {
            check(
                unsafe { (functions.MapMemory)(self.device, memory, 0, size, 0, &mut mapped) },
                "vkMapMemory",
            )
        });
        if let Err(error) = result {
            unsafe {
                (functions.DestroyBuffer)(self.device, buffer, std::ptr::null());
                if memory != 0 {
                    (functions.FreeMemory)(self.device, memory, std::ptr::null());
                }
            }
            return Err(error);
        }
        let id = self
            .next_shared
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                id,
                SharedAllocation {
                    buffer,
                    memory,
                    address: mapped as usize,
                },
            );
        Ok(SharedMemory {
            id,
            address: mapped.cast(),
            size,
        })
    }

    /// Возвращает общую память (её адрес больше не годен).
    pub fn release_shared(&self, id: u64) {
        self.forget_residents_of(id);
        let allocation = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
        if let Some(allocation) = allocation {
            // SAFETY: буфер и память созданы `allocate_shared`; видеокарта ими уже не
            // пользуется — каждый запуск ждёт своего конца.
            unsafe {
                (self.functions.DestroyBuffer)(self.device, allocation.buffer, std::ptr::null());
                (self.functions.FreeMemory)(self.device, allocation.memory, std::ptr::null());
            }
        }
    }

    /// Собранный раньше конвейер.
    pub(crate) fn cached_pipeline(&self, key: &PipelineKey) -> Option<CachedPipeline> {
        self.pipelines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .copied()
    }

    /// Буфер общей памяти по номеру.
    fn shared_buffer(&self, id: u64) -> Option<NonDispatchable> {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
            .map(|allocation| allocation.buffer)
    }

    /// Ошибка, если видеокарта не умеет считать дробные строго.
    fn check_float_rules(&self) -> Result<(), String> {
        if self.keeps_float_rules {
            Ok(())
        } else {
            Err(format!(
                "{} cannot keep the sign of zero, NaN and infinities in its float arithmetic \
                 (`shaderSignedZeroInfNanPreserveFloat32`), which Flick code requires",
                self.name
            ))
        }
    }

    fn memory_type(&self, allowed: u32, wanted: u32) -> Option<u32> {
        (0..self.memory.memoryTypeCount).find(|&index| {
            allowed & (1 << index) != 0
                && self.memory.memoryTypes[index as usize].propertyFlags & wanted == wanted
        })
    }
}

impl Drop for GpuDevice {
    fn drop(&mut self) {
        // SAFETY: устройство и экземпляр созданы этим объектом и больше не используются.
        unsafe {
            if !self.device.is_null() {
                (self.functions.DeviceWaitIdle)(self.device);
                self.forget_all_residents();
                let shared = std::mem::take(
                    &mut *self
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                let pipelines = std::mem::take(
                    &mut *self
                        .pipelines
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                for cached in pipelines.into_values() {
                    (self.functions.DestroyPipeline)(
                        self.device,
                        cached.pipeline,
                        std::ptr::null(),
                    );
                    (self.functions.DestroyPipelineLayout)(
                        self.device,
                        cached.layout,
                        std::ptr::null(),
                    );
                    for layout in cached.set_layouts {
                        (self.functions.DestroyDescriptorSetLayout)(
                            self.device,
                            layout,
                            std::ptr::null(),
                        );
                    }
                }
                let spare_buffers = std::mem::take(
                    &mut *self
                        .spare_buffers
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                for buffer in spare_buffers {
                    (self.functions.DestroyBuffer)(self.device, buffer.buffer, std::ptr::null());
                    (self.functions.FreeMemory)(self.device, buffer.memory, std::ptr::null());
                }
                let spare_images = std::mem::take(
                    &mut *self
                        .spare_images
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                for image in spare_images {
                    (self.functions.DestroyImageView)(self.device, image.view, std::ptr::null());
                    (self.functions.DestroyImage)(self.device, image.image, std::ptr::null());
                    (self.functions.FreeMemory)(self.device, image.memory, std::ptr::null());
                }
                for allocation in shared.into_values() {
                    (self.functions.DestroyBuffer)(
                        self.device,
                        allocation.buffer,
                        std::ptr::null(),
                    );
                    (self.functions.FreeMemory)(self.device, allocation.memory, std::ptr::null());
                }
                (self.functions.DestroyDevice)(self.device, std::ptr::null());
            }
            (self.functions.DestroyInstance)(self.instance, std::ptr::null());
        }
    }
}

/// Сколько буферов и картинок держит запас, и буфер какого размера в него ещё кладётся.
const SPARE_BUFFERS: usize = 32;
const SPARE_IMAGES: usize = 16;
const LARGEST_SPARE_BUFFER: u64 = 64 * 1024 * 1024;

/// Буфер в памяти, видной и процессору, и видеокарте.
struct Buffer {
    buffer: NonDispatchable,
    memory: NonDispatchable,
    size: u64,
}

/// Всё, что создано для одного запуска; освобождается в конце (и при ошибке).
struct Run<'d> {
    device: &'d GpuDevice,
    buffers: Vec<Buffer>,
    shader_modules: Vec<NonDispatchable>,
    set_layouts: Vec<NonDispatchable>,
    pipeline_layouts: Vec<NonDispatchable>,
    pipelines: Vec<NonDispatchable>,
    descriptor_pools: Vec<NonDispatchable>,
    command_pools: Vec<NonDispatchable>,
    fences: Vec<NonDispatchable>,
    images: Vec<drawing::Image>,
    /// Картинки в памяти видеокарты, с которыми работает запуск (`resident`).
    resident_uses: Vec<resident::ResidentUse>,
    /// Заменённые картинки: уничтожаются после работы.
    retired: Vec<resident::Resident>,
    /// Сэмплеры по способам чтения (создаются при первой нужде).
    samplers: Vec<(gpu_code::Sampling, NonDispatchable)>,
    render_passes: Vec<NonDispatchable>,
    framebuffers: Vec<NonDispatchable>,
}

impl<'d> Run<'d> {
    fn new(device: &'d GpuDevice) -> Run<'d> {
        Run {
            device,
            buffers: Vec::new(),
            shader_modules: Vec::new(),
            set_layouts: Vec::new(),
            pipeline_layouts: Vec::new(),
            pipelines: Vec::new(),
            descriptor_pools: Vec::new(),
            command_pools: Vec::new(),
            fences: Vec::new(),
            images: Vec::new(),
            resident_uses: Vec::new(),
            retired: Vec::new(),
            samplers: Vec::new(),
            render_passes: Vec::new(),
            framebuffers: Vec::new(),
        }
    }

    fn functions(&self) -> &'d Functions {
        &self.device.functions
    }

    /// Буфер общей памяти и смещение для `length` байтов (копирования между буфером
    /// и картинкой требуют смещения, кратного 4).
    fn shared_place(
        &self,
        span: SharedSpan,
        length: u64,
    ) -> Result<(NonDispatchable, u64), String> {
        let Some(buffer) = self.device.shared_buffer(span.memory) else {
            return Err(format!("no shared memory {}", span.memory));
        };
        if span.length != length || !span.offset.is_multiple_of(4) {
            return Err(format!(
                "shared bytes: {} from {}, but {length} aligned to 4 are needed",
                span.length, span.offset
            ));
        }
        Ok((buffer, span.offset))
    }

    /// Буфер хранения с этими байтами (не меньше 16 байтов: пустой буфер Vulkan не принимает).
    fn buffer(&mut self, bytes: &[u8]) -> Result<usize, String> {
        let functions = self.functions();
        let device = self.device.device;
        let size = (bytes.len().max(16) as u64).next_multiple_of(16);
        let spare = {
            let mut spare = self
                .device
                .spare_buffers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            spare
                .iter()
                .position(|buffer| buffer.size == size)
                .map(|place| spare.swap_remove(place))
        };
        if let Some(buffer) = spare {
            self.buffers.push(buffer);
            self.write_buffer(self.buffers.len() - 1, bytes)?;
            return Ok(self.buffers.len() - 1);
        }
        let info = vulkan::BufferCreateInfo {
            sType: structure::BUFFER_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            size,
            usage: vulkan::BUFFER_USAGE_STORAGE
                | vulkan::BUFFER_USAGE_VERTEX
                | vulkan::BUFFER_USAGE_TRANSFER_SOURCE
                | vulkan::BUFFER_USAGE_TRANSFER_DESTINATION,
            sharingMode: 0,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: std::ptr::null(),
        };
        let mut buffer = 0;
        check(
            unsafe { (functions.CreateBuffer)(device, &info, std::ptr::null(), &mut buffer) },
            "vkCreateBuffer",
        )?;
        let mut requirements = vulkan::MemoryRequirements::default();
        unsafe { (functions.GetBufferMemoryRequirements)(device, buffer, &mut requirements) };
        let Some(memory_type) = self.device.memory_type(
            requirements.memoryTypeBits,
            vulkan::MEMORY_HOST_VISIBLE | vulkan::MEMORY_HOST_COHERENT,
        ) else {
            unsafe { (functions.DestroyBuffer)(device, buffer, std::ptr::null()) };
            return Err("the video card has no memory the processor can see".to_string());
        };
        let allocate = vulkan::MemoryAllocateInfo {
            sType: structure::MEMORY_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            allocationSize: requirements.size,
            memoryTypeIndex: memory_type,
        };
        let mut memory = 0;
        if let Err(error) = check(
            unsafe { (functions.AllocateMemory)(device, &allocate, std::ptr::null(), &mut memory) },
            "vkAllocateMemory",
        ) {
            unsafe { (functions.DestroyBuffer)(device, buffer, std::ptr::null()) };
            return Err(error);
        }
        self.buffers.push(Buffer {
            buffer,
            memory,
            size,
        });
        check(
            unsafe { (functions.BindBufferMemory)(device, buffer, memory, 0) },
            "vkBindBufferMemory",
        )?;
        self.write_buffer(self.buffers.len() - 1, bytes)?;
        Ok(self.buffers.len() - 1)
    }

    fn write_buffer(&self, index: usize, bytes: &[u8]) -> Result<(), String> {
        let functions = self.functions();
        let buffer = &self.buffers[index];
        let mut mapped: *mut c_void = std::ptr::null_mut();
        check(
            unsafe {
                (functions.MapMemory)(
                    self.device.device,
                    buffer.memory,
                    0,
                    buffer.size,
                    0,
                    &mut mapped,
                )
            },
            "vkMapMemory",
        )?;
        // SAFETY: отображено `size` байтов, `size >= bytes.len()`; остаток — нули.
        unsafe {
            std::ptr::write_bytes(mapped.cast::<u8>(), 0, buffer.size as usize);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.cast::<u8>(), bytes.len());
            (functions.UnmapMemory)(self.device.device, buffer.memory);
        }
        Ok(())
    }

    fn read_buffer(&self, index: usize, bytes: &mut [u8]) -> Result<(), String> {
        let functions = self.functions();
        let buffer = &self.buffers[index];
        let mut mapped: *mut c_void = std::ptr::null_mut();
        check(
            unsafe {
                (functions.MapMemory)(
                    self.device.device,
                    buffer.memory,
                    0,
                    buffer.size,
                    0,
                    &mut mapped,
                )
            },
            "vkMapMemory",
        )?;
        // SAFETY: отображено `size >= bytes.len()` байтов.
        unsafe {
            std::ptr::copy_nonoverlapping(mapped.cast::<u8>(), bytes.as_mut_ptr(), bytes.len());
            (functions.UnmapMemory)(self.device.device, buffer.memory);
        }
        Ok(())
    }

    fn shader_module(&mut self, words: &[u32]) -> Result<NonDispatchable, String> {
        let info = vulkan::ShaderModuleCreateInfo {
            sType: structure::SHADER_MODULE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            codeSize: words.len() * 4,
            pCode: words.as_ptr(),
        };
        let mut module = 0;
        check(
            unsafe {
                (self.functions().CreateShaderModule)(
                    self.device.device,
                    &info,
                    std::ptr::null(),
                    &mut module,
                )
            },
            "vkCreateShaderModule",
        )?;
        self.shader_modules.push(module);
        Ok(module)
    }

    /// Набор привязок: по буферу хранения на привязку.
    fn storage_set_layout(
        &mut self,
        bindings: &[u32],
        stages: u32,
    ) -> Result<NonDispatchable, String> {
        let typed: Vec<(u32, u32)> = bindings
            .iter()
            .map(|&binding| (binding, vulkan::DESCRIPTOR_STORAGE_BUFFER))
            .collect();
        self.set_layout(&typed, stages)
    }

    /// Набор привязок: номер и вид дескриптора у каждой.
    fn set_layout(
        &mut self,
        bindings: &[(u32, u32)],
        stages: u32,
    ) -> Result<NonDispatchable, String> {
        let descriptions: Vec<vulkan::DescriptorSetLayoutBinding> = bindings
            .iter()
            .map(
                |&(binding, descriptor_type)| vulkan::DescriptorSetLayoutBinding {
                    binding,
                    descriptorType: descriptor_type,
                    descriptorCount: 1,
                    stageFlags: stages,
                    pImmutableSamplers: std::ptr::null(),
                },
            )
            .collect();
        let info = vulkan::DescriptorSetLayoutCreateInfo {
            sType: structure::DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            bindingCount: descriptions.len() as u32,
            pBindings: descriptions.as_ptr(),
        };
        let mut layout = 0;
        check(
            unsafe {
                (self.functions().CreateDescriptorSetLayout)(
                    self.device.device,
                    &info,
                    std::ptr::null(),
                    &mut layout,
                )
            },
            "vkCreateDescriptorSetLayout",
        )?;
        self.set_layouts.push(layout);
        Ok(layout)
    }

    fn kernel(
        &mut self,
        program: &GpuProgram,
        kernel: &KernelInterface,
        dispatch: Dispatch,
        shared: &[SharedBinding],
    ) -> Result<Option<GpuTrap>, String> {
        let functions = self.functions();
        let device = self.device.device;
        // Буферы массивов (по привязкам), картинки текстур и буфер ловушек. Массив в общей
        // памяти привязывается как есть; остальные — копией байтов.
        let mut array_buffers = Vec::new();
        let mut array_lengths = Vec::new();
        let mut shared_arrays: Vec<(u32, NonDispatchable, u64, u64)> = Vec::new();
        for array in &kernel.arrays {
            if let Some(binding) = shared
                .iter()
                .find(|binding| binding.binding == array.binding)
            {
                let Some(buffer) = self.device.shared_buffer(binding.memory) else {
                    return Err(format!("no shared memory {}", binding.memory));
                };
                if binding.length == 0 || binding.offset % SHARED_OFFSET_ALIGNMENT != 0 {
                    return Err(format!(
                        "the shared array at binding {} is empty or not aligned",
                        array.binding
                    ));
                }
                shared_arrays.push((array.binding, buffer, binding.offset, binding.length));
                continue;
            }
            let Some(bytes) = dispatch.buffers.get(array.binding as usize) else {
                return Err(format!("no bytes for binding {}", array.binding));
            };
            if bytes.is_empty() {
                // Пустого буфера в Vulkan нет, а длину массива ядро берёт из привязки.
                return Err(format!(
                    "the array at binding {} is empty: the video card has no empty buffers",
                    array.binding
                ));
            }
            array_buffers.push((array.binding, self.buffer(bytes)?));
            array_lengths.push(bytes.len() as u64);
        }
        let textures =
            self.textures(&kernel.textures, dispatch.images, dispatch.buffers, shared)?;
        let trap_buffer = self.buffer(&gpu_code::NO_TRAP)?;
        let mut bindings: Vec<(u32, u32)> = kernel
            .arrays
            .iter()
            .map(|array| (array.binding, vulkan::DESCRIPTOR_STORAGE_BUFFER))
            .collect();
        bindings.extend(
            textures
                .iter()
                .map(|texture| (texture.binding, texture.descriptor_type())),
        );
        let push_size = kernel.push_constant_size.max(4).next_multiple_of(4);
        let key = PipelineKey::Kernel {
            program: program_hash(&program.words),
            name: kernel.name.clone(),
            bindings: bindings.clone(),
        };
        let cached = match self.device.cached_pipeline(&key) {
            Some(cached) => cached,
            None => {
                let arrays_layout = self.set_layout(&bindings, vulkan::STAGE_COMPUTE)?;
                let traps_layout = self.storage_set_layout(&[0], vulkan::STAGE_COMPUTE)?;
                let set_layouts = [arrays_layout, traps_layout];
                let push_range = vulkan::PushConstantRange {
                    stageFlags: vulkan::STAGE_COMPUTE,
                    offset: 0,
                    size: push_size,
                };
                let layout_info = vulkan::PipelineLayoutCreateInfo {
                    sType: structure::PIPELINE_LAYOUT_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                    setLayoutCount: 2,
                    pSetLayouts: set_layouts.as_ptr(),
                    pushConstantRangeCount: 1,
                    pPushConstantRanges: &push_range,
                };
                let mut pipeline_layout = 0;
                check(
                    unsafe {
                        (functions.CreatePipelineLayout)(
                            device,
                            &layout_info,
                            std::ptr::null(),
                            &mut pipeline_layout,
                        )
                    },
                    "vkCreatePipelineLayout",
                )?;
                self.pipeline_layouts.push(pipeline_layout);
                let module = self.shader_module(&program.words)?;
                let entry = CString::new(kernel.name.clone()).map_err(|error| error.to_string())?;
                let pipeline_info = vulkan::ComputePipelineCreateInfo {
                    sType: structure::COMPUTE_PIPELINE_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                    stage: vulkan::PipelineShaderStageCreateInfo {
                        sType: structure::PIPELINE_SHADER_STAGE_CREATE_INFO,
                        pNext: std::ptr::null(),
                        flags: 0,
                        stage: vulkan::STAGE_COMPUTE,
                        module,
                        pName: entry.as_ptr(),
                        pSpecializationInfo: std::ptr::null(),
                    },
                    layout: pipeline_layout,
                    basePipelineHandle: 0,
                    basePipelineIndex: -1,
                };
                let mut pipeline = 0;
                check(
                    unsafe {
                        (functions.CreateComputePipelines)(
                            device,
                            0,
                            1,
                            &pipeline_info,
                            std::ptr::null(),
                            &mut pipeline,
                        )
                    },
                    "vkCreateComputePipelines",
                )?;
                self.pipelines.push(pipeline);
                let cached = CachedPipeline {
                    set_layouts,
                    layout: pipeline_layout,
                    pipeline,
                };
                self.keep_pipeline(key, cached);
                cached
            }
        };
        let (set_layouts, pipeline_layout, pipeline) =
            (cached.set_layouts, cached.layout, cached.pipeline);

        // Наборы привязок.
        let sets = self.descriptor_sets(&set_layouts, &bindings)?;
        let mut buffer_infos = Vec::new();
        // Привязывается ровно столько байтов, сколько в массиве: по длине привязки ядро
        // узнаёт `Count()` (`OpArrayLength`), а сам буфер округлён до 16 байтов.
        for (position, &(_, buffer)) in array_buffers.iter().enumerate() {
            buffer_infos.push(vulkan::DescriptorBufferInfo {
                buffer: self.buffers[buffer].buffer,
                offset: 0,
                range: array_lengths[position],
            });
        }
        buffer_infos.push(vulkan::DescriptorBufferInfo {
            buffer: self.buffers[trap_buffer].buffer,
            offset: 0,
            range: vulkan::WHOLE_SIZE,
        });
        let image_infos = self.texture_infos(&textures)?;
        let shared_infos: Vec<vulkan::DescriptorBufferInfo> = shared_arrays
            .iter()
            .map(
                |&(_, buffer, offset, length)| vulkan::DescriptorBufferInfo {
                    buffer,
                    offset,
                    range: length,
                },
            )
            .collect();
        let mut writes = Vec::new();
        for (position, &(binding, _)) in array_buffers.iter().enumerate() {
            writes.push(storage_write(sets[0], binding, &buffer_infos[position]));
        }
        for (info, &(binding, ..)) in shared_infos.iter().zip(&shared_arrays) {
            writes.push(storage_write(sets[0], binding, info));
        }
        for (texture, info) in textures.iter().zip(&image_infos) {
            writes.push(image_write(
                sets[0],
                texture.binding,
                texture.descriptor_type(),
                info,
            ));
        }
        writes.push(storage_write(
            sets[1],
            0,
            &buffer_infos[array_buffers.len()],
        ));
        unsafe {
            (functions.UpdateDescriptorSets)(
                device,
                writes.len() as u32,
                writes.as_ptr(),
                0,
                std::ptr::null(),
            )
        };

        // Команды: картинки, конвейер, наборы, константы, запуск групп, картинки обратно.
        let mut push_bytes = dispatch.push_constants.to_vec();
        push_bytes.resize(push_size as usize, 0);
        let groups: Vec<u32> = (0..3)
            .map(|axis| {
                dispatch.threads[axis]
                    .div_ceil(kernel.group_size[axis].max(1))
                    .max(1)
            })
            .collect();
        let command_buffer = self.command_buffer()?;
        self.prepare_residents(command_buffer);
        self.upload_textures(
            command_buffer,
            &textures,
            vulkan::PIPELINE_STAGE_COMPUTE_SHADER,
        );
        unsafe {
            (functions.CmdBindPipeline)(command_buffer, vulkan::BIND_POINT_COMPUTE, pipeline);
            (functions.CmdBindDescriptorSets)(
                command_buffer,
                vulkan::BIND_POINT_COMPUTE,
                pipeline_layout,
                0,
                2,
                sets.as_ptr(),
                0,
                std::ptr::null(),
            );
            (functions.CmdPushConstants)(
                command_buffer,
                pipeline_layout,
                vulkan::STAGE_COMPUTE,
                0,
                push_size,
                push_bytes.as_ptr().cast(),
            );
            (functions.CmdDispatch)(command_buffer, groups[0], groups[1], groups[2]);
        }
        self.download_textures(
            command_buffer,
            &textures,
            vulkan::PIPELINE_STAGE_COMPUTE_SHADER,
        );
        self.barrier_before_reading(command_buffer);
        self.submit_and_wait(command_buffer)?;
        self.commit_residents();

        // Ответ: массивы и записанные картинки — обратно в байты запуска, ловушка — из её
        // буфера.
        for &(binding, buffer) in &array_buffers {
            let bytes = &mut dispatch.buffers[binding as usize];
            self.read_buffer(buffer, bytes)?;
        }
        self.read_textures(&textures, dispatch.buffers)?;
        let mut trap = [0u8; 4];
        self.read_buffer(trap_buffer, &mut trap)?;
        Ok(gpu_code::decode_trap(trap))
    }

    /// Наборы по раскладкам `layouts`; в пуле — дескрипторы `bindings` (набор 0) и буфер
    /// ловушек (набор 1).
    fn descriptor_sets(
        &mut self,
        layouts: &[NonDispatchable; 2],
        bindings: &[(u32, u32)],
    ) -> Result<[NonDispatchable; 2], String> {
        let functions = self.functions();
        let device = self.device.device;
        let mut pool_sizes: Vec<vulkan::DescriptorPoolSize> = Vec::new();
        let traps = (0, vulkan::DESCRIPTOR_STORAGE_BUFFER);
        for &(_, descriptor_type) in bindings.iter().chain([&traps]) {
            match pool_sizes
                .iter_mut()
                .find(|size| size.descriptorType == descriptor_type)
            {
                Some(size) => size.descriptorCount += 1,
                None => pool_sizes.push(vulkan::DescriptorPoolSize {
                    descriptorType: descriptor_type,
                    descriptorCount: 1,
                }),
            }
        }
        let pool_info = vulkan::DescriptorPoolCreateInfo {
            sType: structure::DESCRIPTOR_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            maxSets: 2,
            poolSizeCount: pool_sizes.len() as u32,
            pPoolSizes: pool_sizes.as_ptr(),
        };
        let mut pool = 0;
        check(
            unsafe {
                (functions.CreateDescriptorPool)(device, &pool_info, std::ptr::null(), &mut pool)
            },
            "vkCreateDescriptorPool",
        )?;
        self.descriptor_pools.push(pool);
        let allocate_info = vulkan::DescriptorSetAllocateInfo {
            sType: structure::DESCRIPTOR_SET_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            descriptorPool: pool,
            descriptorSetCount: 2,
            pSetLayouts: layouts.as_ptr(),
        };
        let mut sets = [0; 2];
        check(
            unsafe {
                (functions.AllocateDescriptorSets)(device, &allocate_info, sets.as_mut_ptr())
            },
            "vkAllocateDescriptorSets",
        )?;
        Ok(sets)
    }

    /// Новый буфер команд, уже начатый.
    fn command_buffer(&mut self) -> Result<Handle, String> {
        let functions = self.functions();
        let device = self.device.device;
        let pool_info = vulkan::CommandPoolCreateInfo {
            sType: structure::COMMAND_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            queueFamilyIndex: self.device.queue_family,
        };
        let mut pool = 0;
        check(
            unsafe {
                (functions.CreateCommandPool)(device, &pool_info, std::ptr::null(), &mut pool)
            },
            "vkCreateCommandPool",
        )?;
        self.command_pools.push(pool);
        let allocate_info = vulkan::CommandBufferAllocateInfo {
            sType: structure::COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            commandPool: pool,
            level: vulkan::COMMAND_BUFFER_PRIMARY,
            commandBufferCount: 1,
        };
        let mut command_buffer: Handle = std::ptr::null_mut();
        check(
            unsafe {
                (functions.AllocateCommandBuffers)(device, &allocate_info, &mut command_buffer)
            },
            "vkAllocateCommandBuffers",
        )?;
        let begin_info = vulkan::CommandBufferBeginInfo {
            sType: structure::COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: vulkan::COMMAND_BUFFER_ONE_TIME_SUBMIT,
            pInheritanceInfo: std::ptr::null(),
        };
        check(
            unsafe { (functions.BeginCommandBuffer)(command_buffer, &begin_info) },
            "vkBeginCommandBuffer",
        )?;
        Ok(command_buffer)
    }

    /// Только что собранный конвейер переходит из запуска в запас видеокарты: запуск его
    /// больше не уничтожает.
    fn keep_pipeline(&mut self, key: PipelineKey, cached: CachedPipeline) {
        self.set_layouts
            .retain(|layout| !cached.set_layouts.contains(layout));
        self.pipeline_layouts
            .retain(|layout| *layout != cached.layout);
        self.pipelines
            .retain(|pipeline| *pipeline != cached.pipeline);
        self.device
            .pipelines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, cached);
    }

    /// Барьер в конце команд: всё, что записали шейдеры и копирования, видно процессору
    /// после ожидания (без него Vulkan не обещает, что прочитаются новые байты).
    fn barrier_before_reading(&self, command_buffer: Handle) {
        let barrier = vulkan::MemoryBarrier {
            sType: structure::MEMORY_BARRIER,
            pNext: std::ptr::null(),
            srcAccessMask: vulkan::ACCESS_SHADER_WRITE | vulkan::ACCESS_TRANSFER_WRITE,
            dstAccessMask: vulkan::ACCESS_HOST_READ,
        };
        // SAFETY: буфер команд начат и ещё не закончен.
        unsafe {
            (self.functions().CmdPipelineBarrier)(
                command_buffer,
                vulkan::PIPELINE_STAGE_ALL_COMMANDS,
                vulkan::PIPELINE_STAGE_HOST,
                0,
                1,
                &barrier,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
            )
        };
    }

    /// Заканчивает буфер команд, отправляет в очередь и ждёт (до 20 секунд).
    fn submit_and_wait(&mut self, command_buffer: Handle) -> Result<(), String> {
        let functions = self.functions();
        let device = self.device.device;
        check(
            unsafe { (functions.EndCommandBuffer)(command_buffer) },
            "vkEndCommandBuffer",
        )?;
        let fence_info = vulkan::FenceCreateInfo {
            sType: structure::FENCE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
        };
        let mut fence = 0;
        check(
            unsafe { (functions.CreateFence)(device, &fence_info, std::ptr::null(), &mut fence) },
            "vkCreateFence",
        )?;
        self.fences.push(fence);
        let submit = vulkan::SubmitInfo {
            sType: structure::SUBMIT_INFO,
            pNext: std::ptr::null(),
            waitSemaphoreCount: 0,
            pWaitSemaphores: std::ptr::null(),
            pWaitDstStageMask: std::ptr::null(),
            commandBufferCount: 1,
            pCommandBuffers: &command_buffer,
            signalSemaphoreCount: 0,
            pSignalSemaphores: std::ptr::null(),
        };
        check(
            unsafe { (functions.QueueSubmit)(self.device.queue, 1, &submit, fence) },
            "vkQueueSubmit",
        )?;
        check(
            unsafe { (functions.WaitForFences)(device, 1, &fence, 1, 20_000_000_000) },
            "vkWaitForFences",
        )
    }
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        let functions = self.functions();
        let device = self.device.device;
        // SAFETY: всё создано этим запуском; сначала ждём конца работы видеокарты.
        unsafe {
            (functions.DeviceWaitIdle)(device);
            for &fence in &self.fences {
                (functions.DestroyFence)(device, fence, std::ptr::null());
            }
            for &pool in &self.command_pools {
                (functions.DestroyCommandPool)(device, pool, std::ptr::null());
            }
            for &pool in &self.descriptor_pools {
                (functions.DestroyDescriptorPool)(device, pool, std::ptr::null());
            }
            for &(_, sampler) in &self.samplers {
                (functions.DestroySampler)(device, sampler, std::ptr::null());
            }
            for &framebuffer in &self.framebuffers {
                (functions.DestroyFramebuffer)(device, framebuffer, std::ptr::null());
            }
            for &render_pass in &self.render_passes {
                (functions.DestroyRenderPass)(device, render_pass, std::ptr::null());
            }
            // Картинки и буферы — в запас (сверх запаса — освободить).
            let mut spare_images = self
                .device
                .spare_images
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for image in self.images.drain(..) {
                // Картинки памяти видеокарты живут дольше запуска.
                if image.borrowed {
                    continue;
                }
                if image.view != 0 && spare_images.len() < SPARE_IMAGES {
                    spare_images.push(image);
                    continue;
                }
                if image.view != 0 {
                    (functions.DestroyImageView)(device, image.view, std::ptr::null());
                }
                (functions.DestroyImage)(device, image.image, std::ptr::null());
                (functions.FreeMemory)(device, image.memory, std::ptr::null());
            }
            drop(spare_images);
            self.destroy_retired();
            for &pipeline in &self.pipelines {
                (functions.DestroyPipeline)(device, pipeline, std::ptr::null());
            }
            for &layout in &self.pipeline_layouts {
                (functions.DestroyPipelineLayout)(device, layout, std::ptr::null());
            }
            for &layout in &self.set_layouts {
                (functions.DestroyDescriptorSetLayout)(device, layout, std::ptr::null());
            }
            for &module in &self.shader_modules {
                (functions.DestroyShaderModule)(device, module, std::ptr::null());
            }
            let mut spare_buffers = self
                .device
                .spare_buffers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for buffer in self.buffers.drain(..) {
                if spare_buffers.len() < SPARE_BUFFERS && buffer.size <= LARGEST_SPARE_BUFFER {
                    spare_buffers.push(buffer);
                    continue;
                }
                (functions.DestroyBuffer)(device, buffer.buffer, std::ptr::null());
                (functions.FreeMemory)(device, buffer.memory, std::ptr::null());
            }
        }
    }
}

fn storage_write(
    set: NonDispatchable,
    binding: u32,
    info: &vulkan::DescriptorBufferInfo,
) -> vulkan::WriteDescriptorSet {
    vulkan::WriteDescriptorSet {
        sType: structure::WRITE_DESCRIPTOR_SET,
        pNext: std::ptr::null(),
        dstSet: set,
        dstBinding: binding,
        dstArrayElement: 0,
        descriptorCount: 1,
        descriptorType: vulkan::DESCRIPTOR_STORAGE_BUFFER,
        pImageInfo: std::ptr::null(),
        pBufferInfo: info,
        pTexelBufferView: std::ptr::null(),
    }
}

fn image_write(
    set: NonDispatchable,
    binding: u32,
    descriptor_type: u32,
    info: &vulkan::DescriptorImageInfo,
) -> vulkan::WriteDescriptorSet {
    vulkan::WriteDescriptorSet {
        sType: structure::WRITE_DESCRIPTOR_SET,
        pNext: std::ptr::null(),
        dstSet: set,
        dstBinding: binding,
        dstArrayElement: 0,
        descriptorCount: 1,
        descriptorType: descriptor_type,
        pImageInfo: info,
        pBufferInfo: std::ptr::null(),
        pTexelBufferView: std::ptr::null(),
    }
}

/// Есть ли у видеокарты расширение с этим именем.
fn device_has_extension(
    functions: &Functions,
    physical: Handle,
    name: &std::ffi::CStr,
) -> Result<bool, String> {
    let mut count = 0;
    // SAFETY: сначала число, затем сами описания — обычный порядок Vulkan.
    check(
        unsafe {
            (functions.EnumerateDeviceExtensionProperties)(
                physical,
                std::ptr::null(),
                &mut count,
                std::ptr::null_mut(),
            )
        },
        "vkEnumerateDeviceExtensionProperties",
    )?;
    let mut properties = vec![0u8; count as usize * vulkan::EXTENSION_PROPERTIES_SIZE];
    check(
        unsafe {
            (functions.EnumerateDeviceExtensionProperties)(
                physical,
                std::ptr::null(),
                &mut count,
                properties.as_mut_ptr().cast(),
            )
        },
        "vkEnumerateDeviceExtensionProperties",
    )?;
    let wanted = name.to_bytes();
    Ok(properties
        .chunks_exact(vulkan::EXTENSION_PROPERTIES_SIZE)
        .take(count as usize)
        .any(|entry| {
            let end = entry[..256]
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(256);
            &entry[..end] == wanted
        }))
}

fn check(result: vulkan::VkResult, what: &str) -> Result<(), String> {
    if result == vulkan::SUCCESS {
        return Ok(());
    }
    let meaning = match result {
        1 => "VK_NOT_READY",
        2 => "VK_TIMEOUT: the video card did not finish in time",
        -1 => "VK_ERROR_OUT_OF_HOST_MEMORY",
        -2 => "VK_ERROR_OUT_OF_DEVICE_MEMORY",
        -3 => "VK_ERROR_INITIALIZATION_FAILED",
        -4 => "VK_ERROR_DEVICE_LOST: the video card stopped responding",
        -5 => "VK_ERROR_MEMORY_MAP_FAILED",
        -6 => "VK_ERROR_LAYER_NOT_PRESENT",
        -7 => "VK_ERROR_EXTENSION_NOT_PRESENT",
        -8 => "VK_ERROR_FEATURE_NOT_PRESENT",
        -9 => "VK_ERROR_INCOMPATIBLE_DRIVER: there is no Vulkan driver for a video card",
        -1_000_012_000 => "VK_ERROR_INVALID_SHADER_NV",
        _ => "an unknown Vulkan error",
    };
    Err(format!("{what} failed: {meaning} ({result})"))
}

/// Байты массива чисел.
fn bytemuck_bytes(words: &[u64]) -> &[u8] {
    // SAFETY: у `u64` нет запрещённых значений байтов; длина — в байтах того же массива.
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), std::mem::size_of_val(words)) }
}
