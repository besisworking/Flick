//! Ядра Flick → SPIR-V → свой исполнитель SPIR-V (`gpu_code::simulator`). Те же проверки
//! на настоящей видеокарте — в `gpu_device/tests/real_card.rs`.

mod engine {
    pub use gpu_code::simulator::Simulator;

    /// Допуск деления и корня в единицах последнего разряда: исполнитель считает точно.
    pub const ROUNDED_ULPS: u32 = 0;

    /// Исполнитель для модуля программы.
    pub fn for_program(program: &gpu_code::GpuProgram) -> Simulator {
        Simulator::new(&program.words).unwrap_or_else(|error| panic!("{error}"))
    }
}

include!("shared/execution_cases.rs");
