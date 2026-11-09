//! Ассемблерная вставка (`assembly`): регистры входов, команды как есть, регистры выходов.
//!
//! ```text
//! push s…              ; регистры значений, которые трогают команды (rbx, r8–r10, r12–r15)
//! push вход…; pop r…   ; входы — через стек, так порядок пересылок не важен
//! команды
//! push выход…          ; выходы — на стек, пока регистры значений не вернулись
//! mov s, [rsp + …]     ; регистры значений — на место
//! mov [адрес], выход…  ; выходы — по адресам мест
//! add rsp, 8·(s + выходы)
//! ```
//!
//! Проверка типов уже убедилась, что команды пишут только объявленные регистры, а `rsp` и
//! `rbp` не трогают. Стек команды обязаны вернуть таким, каким он был.

use intermediate_representation::{IrType, ValueId};
use x86_assembly::RegisterSet;

use super::GenerationResult;
use super::function::FunctionGenerator;
use crate::encoding::{ArithmeticOperation, Memory, Register, Width};

/// Регистры, в которых генератор держит значения (их вставка обязана вернуть).
const VALUE_REGISTERS: [u8; 8] = [3, 8, 9, 10, 12, 13, 14, 15];

const REGISTERS: [Register; 16] = [
    Register::Rax,
    Register::Rcx,
    Register::Rdx,
    Register::Rbx,
    Register::Rsp,
    Register::Rbp,
    Register::Rsi,
    Register::Rdi,
    Register::R8,
    Register::R9,
    Register::R10,
    Register::R11,
    Register::R12,
    Register::R13,
    Register::R14,
    Register::R15,
];

impl FunctionGenerator<'_> {
    pub(super) fn generate_assembly(
        &mut self,
        commands: &[String],
        inputs: &[(u8, ValueId)],
        outputs: &[(u8, ValueId)],
        clobbers: &[u8],
    ) -> GenerationResult<()> {
        let mut code = Vec::new();
        let mut touched = RegisterSet::default();
        for command in commands {
            let assembled = x86_assembly::assemble(command)
                .map_err(|error| format!("cannot assemble `{command}`: {error}"))?;
            code.extend_from_slice(&assembled.bytes);
            touched = touched.union(assembled.writes);
        }
        for register in inputs
            .iter()
            .chain(outputs)
            .map(|(register, _)| *register)
            .chain(clobbers.iter().copied())
        {
            touched.insert(register);
        }
        let saved: Vec<Register> = VALUE_REGISTERS
            .iter()
            .filter(|register| touched.contains(**register))
            .map(|register| REGISTERS[usize::from(*register)])
            .collect();
        for register in &saved {
            self.assembler.push(*register);
        }
        for (_, value) in inputs {
            self.load(Register::Rax, *value)?;
            self.assembler.push(Register::Rax);
        }
        for (register, _) in inputs.iter().rev() {
            self.assembler.pop(REGISTERS[usize::from(*register)]);
        }
        self.assembler.emit_bytes(&code);
        for (register, _) in outputs {
            self.assembler.push(REGISTERS[usize::from(*register)]);
        }
        let word = |count: usize| (8 * count) as i32;
        for (number, register) in saved.iter().enumerate() {
            let depth = outputs.len() + saved.len() - 1 - number;
            self.assembler.load(
                Width::Quad,
                *register,
                Memory::at(Register::Rsp, word(depth)),
            );
        }
        for (number, (_, place)) in outputs.iter().enumerate() {
            let width = match self.function.value_type(*place) {
                IrType::Pointer(target) => match target.as_ref() {
                    IrType::Integer(integer) => Width::of_bits(integer.bits),
                    _ => None,
                },
                _ => None,
            }
            .ok_or("an `assembly` output is not a pointer to an integer")?;
            self.load(Register::Rax, *place)?;
            let depth = outputs.len() - 1 - number;
            self.assembler.load(
                Width::Quad,
                Register::Rcx,
                Memory::at(Register::Rsp, word(depth)),
            );
            self.assembler
                .store(width, Memory::at(Register::Rax, 0), Register::Rcx);
        }
        let pushed = saved.len() + outputs.len();
        if pushed > 0 {
            self.assembler.arithmetic_immediate(
                ArithmeticOperation::Add,
                Width::Quad,
                Register::Rsp,
                word(pushed),
            );
        }
        // Команды меняют флаги.
        self.float_flags = None;
        Ok(())
    }
}
