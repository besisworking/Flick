//! Свой генератор машинного кода x86-64 (`docs/codegen-v1.md`).
//!
//! - `encoding` — кодирование команд процессора в байты;
//! - `generation` — перевод функций IR в команды и сборка программы.
//!
//! Наименьший процессор — x86-64-v3 (AVX2, BMI1/2, LZCNT, FMA): всё, что вышло после 2013
//! года. Старые процессоры не поддерживаются — ради простоты и скорости.

pub mod encoding;
pub mod generation;

pub use generation::{GeneratedProgram, GenerationError, SystemConvention, generate_program};
