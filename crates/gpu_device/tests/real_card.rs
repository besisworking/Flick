//! Те же проверки ядер, что у исполнителя SPIR-V (`gpu_code/tests/shared/execution_cases.rs`),
//! на настоящей видеокарте через Vulkan. Ответы видеокарты сверяются с формулами и с
//! интерпретатором теми же утверждениями.
//!
//! Нет Vulkan — проверки идут на исполнителе SPIR-V (с пометкой в выводе). Переменная
//! окружения `FLICK_REQUIRE_GPU=1` делает отсутствие видеокарты ошибкой: так проверяют на
//! машине, где она есть.

mod engine {
    use std::sync::{Mutex, OnceLock};

    /// Допуск деления и корня в единицах последнего разряда: видеокарта считает их со своей
    /// точностью (Vulkan допускает до 2,5 единицы).
    pub const ROUNDED_ULPS: u32 = 3;

    use gpu_code::GpuProgram;
    use gpu_code::simulator::{Dispatch, GpuTrap, ShaderCall, ShaderResult};
    use gpu_device::GpuDevice;

    /// Одна видеокарта на все проверки (они идут в нескольких потоках — по очереди).
    fn device() -> Option<&'static Mutex<GpuDevice>> {
        static DEVICE: OnceLock<Option<Mutex<GpuDevice>>> = OnceLock::new();
        DEVICE
            .get_or_init(|| match GpuDevice::open() {
                Ok(device) => {
                    eprintln!("video card: {}", device.name());
                    Some(Mutex::new(device))
                }
                Err(error) => {
                    assert!(
                        std::env::var("FLICK_REQUIRE_GPU").as_deref() != Ok("1"),
                        "a video card is required: {error}"
                    );
                    eprintln!("no video card ({error}): the checks run on the SPIR-V simulator");
                    None
                }
            })
            .as_ref()
    }

    /// Исполнитель с той же записью, что у `gpu_code::simulator::Simulator`: ядра — на
    /// видеокарте (если она есть), отдельные вызовы шейдеров — на исполнителе (рисование
    /// целиком проверяется в `drawing.rs`).
    pub struct Simulator {
        simulator: gpu_code::simulator::Simulator,
        program: Option<GpuProgram>,
    }

    impl Simulator {
        /// Только исполнитель (для проверок самого исполнителя, например поиска гонок).
        pub fn new(words: &[u32]) -> Result<Simulator, String> {
            Ok(Simulator {
                simulator: gpu_code::simulator::Simulator::new(words)?,
                program: None,
            })
        }

        pub fn run(&self, dispatch: Dispatch) -> Result<Option<GpuTrap>, String> {
            let (Some(program), Some(device)) = (&self.program, device()) else {
                return self.simulator.run(dispatch);
            };
            let device = device
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if dispatch.images.is_empty() {
                return device.run_kernel(program, dispatch);
            }
            // Текстуры: видеокарта сглаживает и округляет в своей точности (`gpu-v1.md`,
            // «Текстуры»), поэтому её точки сверяются с исполнителем с допуском, а дальше
            // проверка идёт по точному ответу исполнителя.
            let mut card_buffers = dispatch.buffers.to_vec();
            let card_trap = device.run_kernel(
                program,
                Dispatch {
                    kernel: dispatch.kernel,
                    threads: dispatch.threads,
                    buffers: &mut card_buffers,
                    images: dispatch.images,
                    push_constants: dispatch.push_constants,
                },
            )?;
            // Те же текстуры из общей памяти: их копирует сама видеокарта, ответ — тот же до
            // бита.
            let mut shared_buffers = dispatch.buffers.to_vec();
            let mut shared = Vec::new();
            for image in dispatch.images {
                let bytes = &mut shared_buffers[image.binding as usize];
                let memory = device.allocate_shared(bytes.len() as u64)?;
                // SAFETY: общая память не меньше `bytes.len()` байтов, отображена.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), memory.address, bytes.len())
                };
                shared.push((image.binding, memory, bytes.len()));
                bytes.clear();
            }
            let bindings: Vec<gpu_device::SharedBinding> = shared
                .iter()
                .map(|&(binding, memory, length)| gpu_device::SharedBinding {
                    binding,
                    memory: memory.id,
                    offset: 0,
                    length: length as u64,
                })
                .collect();
            let shared_trap = device.run_kernel_sharing(
                program,
                Dispatch {
                    kernel: dispatch.kernel,
                    threads: dispatch.threads,
                    buffers: &mut shared_buffers,
                    images: dispatch.images,
                    push_constants: dispatch.push_constants,
                },
                &bindings,
            )?;
            for &(binding, memory, length) in &shared {
                // Записанные текстуры живут картинками в памяти видеокарты: точки — обратно.
                device.download_resident(gpu_device::SharedSpan {
                    memory: memory.id,
                    offset: 0,
                    length: length as u64,
                })?;
                // SAFETY: те же `length` байтов общей памяти.
                shared_buffers[binding as usize] =
                    unsafe { std::slice::from_raw_parts(memory.address, length) }.to_vec();
                device.release_shared(memory.id);
            }
            assert_eq!(
                shared_trap, card_trap,
                "{}: the trap from shared memory",
                dispatch.kernel
            );
            assert!(
                shared_buffers == card_buffers,
                "{}: textures in shared memory give other points",
                dispatch.kernel
            );
            let images = dispatch.images;
            let kernel = dispatch.kernel;
            let buffers = &mut *dispatch.buffers;
            let trap = self.simulator.run(Dispatch {
                kernel,
                threads: dispatch.threads,
                buffers,
                images,
                push_constants: dispatch.push_constants,
            })?;
            assert_eq!(card_trap, trap, "{kernel}: the trap on the video card");
            for (binding, (card, exact)) in card_buffers.iter().zip(buffers.iter()).enumerate() {
                let image = images
                    .iter()
                    .find(|image| image.binding as usize == binding);
                // Дробная картинка: числа сравниваются с допуском (веса сглаживания у
                // видеокарты — до 1/256).
                if image.is_some_and(|image| image.float) {
                    let lanes = |bytes: &[u8]| -> Vec<f32> {
                        bytes
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|lane| f32::from_le_bytes(*lane))
                            .collect()
                    };
                    let (card_lanes, exact_lanes) = (lanes(card), lanes(exact));
                    let worst = card_lanes
                        .iter()
                        .zip(&exact_lanes)
                        .map(|(left, right)| (left - right).abs() / (0.05 + 0.002 * right.abs()))
                        .fold(0.0f32, f32::max);
                    assert!(
                        card.len() == exact.len() && worst <= 1.0,
                        "{kernel}: float binding {binding} differs on the video card ({worst} of the limit)"
                    );
                    continue;
                }
                let is_image = image.is_some();
                let worst = card
                    .iter()
                    .zip(exact)
                    .map(|(left, right)| left.abs_diff(*right))
                    .max()
                    .unwrap_or(0);
                let limit = if is_image { 2 } else { 0 };
                // Первые расхождения — по точкам (по 4 байта), чтобы было видно, где именно.
                let differences: Vec<String> = card
                    .chunks(4)
                    .zip(exact.chunks(4))
                    .enumerate()
                    .filter(|(_, (left, right))| {
                        left.iter().zip(*right).any(|(a, b)| a.abs_diff(*b) > limit)
                    })
                    .take(12)
                    .map(|(point, (left, right))| {
                        format!("#{point}: card {left:?}, exact {right:?}")
                    })
                    .collect();
                assert!(
                    card.len() == exact.len() && worst <= limit,
                    "{kernel}: binding {binding} differs by {worst} on the video card (limit {limit}); images {images:?}; {}",
                    differences.join("; ")
                );
            }
            Ok(trap)
        }

        pub fn run_shader(&self, call: ShaderCall) -> Result<ShaderResult, String> {
            self.simulator.run_shader(call)
        }
    }

    pub fn for_program(program: &GpuProgram) -> Simulator {
        // `FLICK_DUMP_SPIRV=папка`: модуль — в файл, чтобы проверить его `spirv-val`.
        if let Ok(folder) = std::env::var("FLICK_DUMP_SPIRV") {
            let bytes: Vec<u8> = program
                .words
                .iter()
                .flat_map(|word| word.to_le_bytes())
                .collect();
            // Имя — по отпечатку слов: одинаковые модули пишутся в один файл.
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for byte in &bytes {
                hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
            }
            let _ = std::fs::create_dir_all(&folder);
            let path = std::path::Path::new(&folder).join(format!("{hash:016x}.spv"));
            std::fs::write(&path, bytes)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        }
        Simulator {
            simulator: gpu_code::simulator::Simulator::new(&program.words)
                .unwrap_or_else(|error| panic!("{error}")),
            program: Some(program.clone()),
        }
    }
}

include!("../../gpu_code/tests/shared/execution_cases.rs");

/// Видеокарта открывается и называет себя (или честно говорит, что её нет).
#[test]
fn the_video_card_opens_or_says_why_not() {
    match gpu_device::GpuDevice::open() {
        Ok(device) => assert!(!device.name().is_empty()),
        Err(error) => {
            assert!(
                std::env::var("FLICK_REQUIRE_GPU").as_deref() != Ok("1"),
                "{error}"
            );
            assert!(
                error.contains("Vulkan") || error.contains("video card"),
                "{error}"
            );
        }
    }
}

/// Общая память: процессор пишет числа прямо в неё, ядро меняет их на месте без
/// копирования, процессор читает ответ по тому же адресу.
#[test]
fn kernels_change_shared_memory_in_place() {
    let Ok(device) = gpu_device::GpuDevice::open() else {
        assert!(std::env::var("FLICK_REQUIRE_GPU").as_deref() != Ok("1"));
        return;
    };
    let lines = [
        "kernel(64) function void Twice(GpuThread thread, exclusive GpuArray<uint32> values, uint32 add)",
        "{",
        "    values[thread.index] = values[thread.index] * 2 + add",
        "}",
    ];
    let (_, program, _) = compile(&lines);
    let count = 1000usize;
    let memory = device
        .allocate_shared((count * 4) as u64)
        .unwrap_or_else(|error| panic!("{error}"));
    // SAFETY: общая память на `count` чисел, отображённая для процессора.
    let numbers = unsafe { std::slice::from_raw_parts_mut(memory.address.cast::<u32>(), count) };
    for (index, number) in numbers.iter_mut().enumerate() {
        *number = index as u32;
    }
    let push = launch(&program, "game.Twice", [count as u32, 1, 1], &[7]);
    let mut buffers = vec![Vec::new()];
    let trap = device
        .run_kernel_sharing(
            &program,
            Dispatch {
                kernel: "game.Twice",
                threads: [count as u32, 1, 1],
                buffers: &mut buffers,
                images: &[],
                push_constants: &push,
            },
            &[gpu_device::SharedBinding {
                binding: 0,
                memory: memory.id,
                offset: 0,
                length: (count * 4) as u64,
            }],
        )
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(trap, None);
    for (index, number) in numbers.iter().enumerate() {
        assert_eq!(*number, index as u32 * 2 + 7);
    }
    device.release_shared(memory.id);
}

/// Без ожидания: три запуска подряд копятся в одной пачке, пока процессору не понадобится
/// ответ; видеокарта отвечает, что работает с памятью, ответ после `finish_work` — как у
/// трёх запусков с ожиданием. Остановка видеокарты находится, когда пачка сделана.
#[test]
fn deferred_kernels_wait_only_when_asked() {
    let Ok(device) = gpu_device::GpuDevice::open() else {
        assert!(std::env::var("FLICK_REQUIRE_GPU").as_deref() != Ok("1"));
        return;
    };
    let lines = [
        "kernel(64) function void Twice(GpuThread thread, exclusive GpuArray<uint32> values, uint32 add)",
        "{",
        "    values[thread.index] = values[thread.index] * 2 + add",
        "}",
        "kernel(64) function void Divide(GpuThread thread, exclusive GpuArray<uint32> values, uint32 by)",
        "{",
        "    values[thread.index] = values[thread.index] / by",
        "}",
    ];
    let (_, program, _) = compile(&lines);
    let count = 1000usize;
    let memory = device
        .allocate_shared((count * 4) as u64)
        .unwrap_or_else(|error| panic!("{error}"));
    // SAFETY: общая память на `count` чисел, отображённая для процессора.
    let numbers = unsafe { std::slice::from_raw_parts_mut(memory.address.cast::<u32>(), count) };
    for (index, number) in numbers.iter_mut().enumerate() {
        *number = index as u32;
    }
    let span = gpu_device::SharedSpan {
        memory: memory.id,
        offset: 0,
        length: (count * 4) as u64,
    };
    let binding = [gpu_device::SharedBinding {
        binding: 0,
        memory: memory.id,
        offset: 0,
        length: (count * 4) as u64,
    }];
    device
        .set_deferred(true)
        .unwrap_or_else(|error| panic!("{error}"));
    let run = |kernel: &str, value: u32| {
        let push = launch(&program, kernel, [count as u32, 1, 1], &[value]);
        let mut buffers = vec![Vec::new()];
        device
            .run_kernel_sharing(
                &program,
                Dispatch {
                    kernel,
                    threads: [count as u32, 1, 1],
                    buffers: &mut buffers,
                    images: &[],
                    push_constants: &push,
                },
                &binding,
            )
            .unwrap_or_else(|error| panic!("{error}"))
    };
    for _ in 0..3 {
        assert_eq!(run("game.Twice", 7), None);
    }
    assert!(gpu_device::memory_in_use());
    assert!(device.memory_conflict(span, false));
    device
        .finish_work()
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(!device.memory_conflict(span, true));
    assert_eq!(device.take_trap(), None);
    for (index, number) in numbers.iter().enumerate() {
        assert_eq!(*number, ((index as u32 * 2 + 7) * 2 + 7) * 2 + 7);
    }
    // Деление на ноль: запуск отвечает «без остановки», остановка — после ожидания.
    assert_eq!(run("game.Divide", 0), None);
    device
        .finish_work()
        .unwrap_or_else(|error| panic!("{error}"));
    let trap = device.take_trap();
    assert_eq!(
        trap.map(|trap| trap.code),
        Some(gpu_code::trap_codes::DIVISION_BY_ZERO)
    );
    device
        .set_deferred(false)
        .unwrap_or_else(|error| panic!("{error}"));
    device.release_shared(memory.id);
}
