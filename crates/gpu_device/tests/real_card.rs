//! Те же проверки ядер, что у исполнителя SPIR-V (`gpu_code/tests/shared/execution_cases.rs`),
//! на настоящей видеокарте через Vulkan. Ответы видеокарты сверяются с формулами и с
//! интерпретатором теми же утверждениями.
//!
//! Нет Vulkan — проверки идут на исполнителе SPIR-V (с пометкой в выводе). Переменная
//! окружения `FLICK_REQUIRE_GPU=1` делает отсутствие видеокарты ошибкой: так проверяют на
//! машине, где она есть.

mod engine {
    use std::sync::{Mutex, OnceLock};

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
    /// видеокарте (если она есть и умеет всё, что ядру нужно), шейдеры — пока на исполнителе.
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
            if !dispatch.images.is_empty() {
                // Текстуры на видеокарте — следующий шаг.
                return self.simulator.run(dispatch);
            }
            let device = device
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            device.run_kernel(program, dispatch)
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
