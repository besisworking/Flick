//! `Gpu.Run` из машинного кода на настоящей видеокарте.
//!
//! Машинный код зовёт `flick_runtime_gpu_run(ядро, x, y, z, адреса)` (`machine_code::
//! GPU_RUN_NAME`). Если программа подключена к видеокарте (`attach_gpu`), здесь байты
//! массивов и текстур читаются из памяти программы по раскладке `DataLayout`, ядро
//! выполняется через `gpu_device`, и записанные массивы и текстуры копируются обратно.
//! Без видеокарты ответ — 0, и то же ядро выполняется циклами на процессоре.
//!
//! Если видеокарта отказала (ошибка Vulkan до запуска), программа об этом узнаёт одной
//! строкой, и все ядра дальше идут на процессоре: до конца запуска видеокарта не меняла
//! память программы, поэтому повтор на процессоре даёт тот же ответ.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};

use gpu_code::GpuProgram;
use gpu_code::simulator::{Dispatch, GpuTrap, ImageSize};
use gpu_device::GpuDevice;
use intermediate_representation::{DataLayout, IrType, Module};
use machine_code::RuntimeTrap;

/// Видеокарта программы и что нужно знать о каждом ядре.
pub struct GpuRunner {
    device: GpuDevice,
    program: GpuProgram,
    /// План ядра по номеру его функции IR.
    kernels: HashMap<usize, KernelPlan>,
}

/// Как превратить аргументы ядра в запуск.
struct KernelPlan {
    name: String,
    push_constant_size: u32,
    parameters: Vec<ParameterPlan>,
    /// Сколько привязок набора 0 (массивы и текстуры по порядку параметров).
    binding_count: usize,
}

/// Аргумент ядра после `GpuThread`.
enum ParameterPlan {
    /// `GpuArray<T>` / `GpuAtomicArray<T>`: где в структуре массив и размер элемента.
    Array {
        binding: usize,
        items_offset: u64,
        element_size: u64,
        is_written: bool,
    },
    /// `GpuTexture`: где ширина, высота и точки.
    Texture {
        binding: usize,
        width_offset: u64,
        height_offset: u64,
        texels_offset: u64,
        is_written: bool,
    },
    /// Значение: байты в константы запуска.
    Value {
        push_offset: u32,
        size: u64,
        is_boolean: bool,
    },
}

impl GpuRunner {
    /// Связывает модуль SPIR-V программы с её функциями IR (ядра — по полным именам).
    pub fn new(
        device: GpuDevice,
        program: GpuProgram,
        module: &Module,
    ) -> Result<GpuRunner, String> {
        let layout = DataLayout::new(module);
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
                    (Some("GpuArray" | "GpuAtomicArray"), Some(id)) => {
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
                    (Some("GpuTexture"), Some(id)) => {
                        let offsets = &layout.structs[id.0].field_offsets;
                        let is_written = interface
                            .textures
                            .iter()
                            .find(|texture| texture.binding as usize == binding)
                            .is_some_and(|texture| texture.is_written);
                        parameters.push(ParameterPlan::Texture {
                            binding,
                            width_offset: offsets[1],
                            height_offset: offsets[2],
                            texels_offset: offsets[3],
                            is_written,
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
                },
            );
        }
        Ok(GpuRunner {
            device,
            program,
            kernels,
        })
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
                } => {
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
                    let length = count as usize * 4;
                    // SAFETY: точки текстуры — `count` чисел `uint32` по адресу `data`.
                    buffers[binding] = unsafe { std::slice::from_raw_parts(data, length) }.to_vec();
                    images.push(ImageSize {
                        binding: binding as u32,
                        width,
                        height,
                    });
                    if is_written {
                        write_back.push((binding, data.cast_mut()));
                    }
                }
                ParameterPlan::Value {
                    push_offset,
                    size,
                    is_boolean,
                } => {
                    let start = push_offset as usize;
                    if is_boolean {
                        // SAFETY: `boolean` — один байт в месте стека.
                        let value = u32::from(unsafe { address.read() } != 0);
                        push[start..start + 4].copy_from_slice(&value.to_le_bytes());
                    } else {
                        // SAFETY: значение — `size` байтов по адресу.
                        let bytes = unsafe { std::slice::from_raw_parts(address, size as usize) };
                        push[start..start + size as usize].copy_from_slice(bytes);
                    }
                }
            }
        }
        let trap = self.device.run_kernel(
            &self.program,
            Dispatch {
                kernel: &plan.name,
                threads: counts,
                buffers: &mut buffers,
                images: &images,
                push_constants: &push,
            },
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
    *runner().lock().unwrap_or_else(PoisonError::into_inner) = Some(gpu);
}

/// Отключает видеокарту: ядра снова идут на процессоре.
pub fn detach_gpu() {
    *runner().lock().unwrap_or_else(PoisonError::into_inner) = None;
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
    let mut guard = runner().lock().unwrap_or_else(PoisonError::into_inner);
    let Some(gpu) = guard.as_ref() else {
        return 0;
    };
    let counts = [count_x as u32, count_y as u32, count_z as u32];
    // SAFETY: машинный код кладёт таблицу адресов аргументов ядра (`GPU_RUN_NAME`).
    match unsafe { gpu.run(kernel as usize, counts, addresses) } {
        Ok(None) => 1,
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
            *guard = None;
            0
        }
    }
}
