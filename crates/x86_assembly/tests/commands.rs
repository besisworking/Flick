//! Байты команд сверены с GNU `as` (синтаксис Intel, `.intel_syntax noprefix`). Там, где
//! у `as` есть более короткая равнозначная запись (`cmp al, 3`, `xchg rax, …`, сдвиг на 1),
//! проверяются другие регистры: здесь всегда общая форма.

use x86_assembly::{RegisterSet, assemble};

fn bytes(text: &str) -> Vec<u8> {
    match assemble(text) {
        Ok(command) => command.bytes,
        Err(error) => panic!("`{text}`: {error}"),
    }
}

#[test]
fn commands_match_the_gnu_assembler() {
    let expected: &[(&str, &[u8])] = &[
        ("rdmsr", &[0x0F, 0x32]),
        ("wrmsr", &[0x0F, 0x30]),
        ("cpuid", &[0x0F, 0xA2]),
        ("cli", &[0xFA]),
        ("hlt", &[0xF4]),
        ("iretq", &[0x48, 0xCF]),
        ("mov cr3, rax", &[0x0F, 0x22, 0xD8]),
        ("mov rax, cr0", &[0x0F, 0x20, 0xC0]),
        ("mov cr8, r9", &[0x45, 0x0F, 0x22, 0xC1]),
        ("mov rax, rcx", &[0x48, 0x89, 0xC8]),
        ("mov r12d, r13d", &[0x45, 0x89, 0xEC]),
        ("mov sil, al", &[0x40, 0x88, 0xC6]),
        ("mov rax, 5", &[0x48, 0xC7, 0xC0, 0x05, 0x00, 0x00, 0x00]),
        (
            "mov rdx, 0x123456789",
            &[0x48, 0xBA, 0x89, 0x67, 0x45, 0x23, 0x01, 0x00, 0x00, 0x00],
        ),
        ("mov eax, 0xFFFFFFFF", &[0xB8, 0xFF, 0xFF, 0xFF, 0xFF]),
        ("mov r8w, 7", &[0x66, 0x41, 0xB8, 0x07, 0x00]),
        ("mov rax, [rcx]", &[0x48, 0x8B, 0x01]),
        ("mov rax, [r12 + 8]", &[0x49, 0x8B, 0x44, 0x24, 0x08]),
        ("mov [r13], ecx", &[0x41, 0x89, 0x4D, 0x00]),
        (
            "mov [rdx - 0x200], bl",
            &[0x88, 0x9A, 0x00, 0xFE, 0xFF, 0xFF],
        ),
        (
            "mov qword ptr [rax], 1",
            &[0x48, 0xC7, 0x00, 0x01, 0x00, 0x00, 0x00],
        ),
        ("add rax, rbx", &[0x48, 0x01, 0xD8]),
        ("xor eax, eax", &[0x31, 0xC0]),
        ("sub r15, 1", &[0x49, 0x83, 0xEF, 0x01]),
        ("and ecx, 0xFF00", &[0x81, 0xE1, 0x00, 0xFF, 0x00, 0x00]),
        ("cmp cl, 3", &[0x80, 0xF9, 0x03]),
        ("or rdx, [rsi + 16]", &[0x48, 0x0B, 0x56, 0x10]),
        ("test rax, rax", &[0x48, 0x85, 0xC0]),
        ("test edx, 0x20", &[0xF7, 0xC2, 0x20, 0x00, 0x00, 0x00]),
        ("shl rdx, 32", &[0x48, 0xC1, 0xE2, 0x20]),
        ("shr eax, cl", &[0xD3, 0xE8]),
        ("sar r9b, 2", &[0x41, 0xC0, 0xF9, 0x02]),
        ("inc rax", &[0x48, 0xFF, 0xC0]),
        ("not r11d", &[0x41, 0xF7, 0xD3]),
        ("bswap eax", &[0x0F, 0xC8]),
        ("bswap r10", &[0x49, 0x0F, 0xCA]),
        ("xchg rcx, rdx", &[0x48, 0x87, 0xD1]),
        ("lea rax, [rbx + 4]", &[0x48, 0x8D, 0x43, 0x04]),
        ("popcnt rax, rcx", &[0xF3, 0x48, 0x0F, 0xB8, 0xC1]),
        ("lzcnt ecx, edx", &[0xF3, 0x0F, 0xBD, 0xCA]),
        ("movzx eax, al", &[0x0F, 0xB6, 0xC0]),
        ("movzx rcx, word ptr [rdi]", &[0x48, 0x0F, 0xB7, 0x0F]),
        ("movsxd rax, ecx", &[0x48, 0x63, 0xC1]),
        ("rdrand rax", &[0x48, 0x0F, 0xC7, 0xF0]),
        ("push r12", &[0x41, 0x54]),
        ("pop rax", &[0x58]),
        ("pushfq", &[0x9C]),
        ("in al, dx", &[0xEC]),
        ("in ax, dx", &[0x66, 0xED]),
        ("in eax, 0x60", &[0xE5, 0x60]),
        ("out dx, al", &[0xEE]),
        ("out 0x80, al", &[0xE6, 0x80]),
        ("lgdt [rax]", &[0x0F, 0x01, 0x10]),
        ("lidt [r12]", &[0x41, 0x0F, 0x01, 0x1C, 0x24]),
        ("invlpg [rdi]", &[0x0F, 0x01, 0x3F]),
        ("clflush [rsi + 64]", &[0x0F, 0xAE, 0x7E, 0x40]),
        ("ltr ax", &[0x0F, 0x00, 0xD8]),
        ("xgetbv", &[0x0F, 0x01, 0xD0]),
        ("swapgs", &[0x0F, 0x01, 0xF8]),
        ("lfence", &[0x0F, 0xAE, 0xE8]),
        ("pause", &[0xF3, 0x90]),
    ];
    for (text, expected) in expected {
        assert_eq!(bytes(text), expected.to_vec(), "`{text}`");
    }
}

#[test]
fn commands_report_the_registers_they_use() {
    let cpuid = assemble("cpuid").unwrap();
    assert_eq!(cpuid.reads, RegisterSet::of(&[0, 1]));
    assert_eq!(cpuid.writes, RegisterSet::of(&[0, 1, 2, 3]));
    let shift = assemble("shl rdx, cl").unwrap();
    assert_eq!(shift.reads, RegisterSet::of(&[1, 2]));
    assert_eq!(shift.writes, RegisterSet::of(&[2]));
    let clear = assemble("xor eax, eax").unwrap();
    assert!(clear.reads.is_empty());
    assert_eq!(clear.writes, RegisterSet::of(&[0]));
    let store = assemble("mov [rdi + 8], rsi").unwrap();
    assert_eq!(store.reads, RegisterSet::of(&[6, 7]));
    assert!(store.writes.is_empty());
    let port = assemble("in al, dx").unwrap();
    assert_eq!(port.reads, RegisterSet::of(&[2]));
    assert_eq!(port.writes, RegisterSet::of(&[0]));
}

#[test]
fn wrong_commands_are_explained() {
    let error = |text: &str| assemble(text).unwrap_err();
    assert_eq!(error("frobnicate rax"), "unknown command `frobnicate`");
    assert_eq!(
        error("mov rsp, rax"),
        "`rsp` belongs to the compiler (the stack and the frame)"
    );
    assert_eq!(
        error("mov rax, [rbp + 8]"),
        "`rbp` belongs to the compiler (the stack and the frame)"
    );
    assert_eq!(
        error("add al, 300"),
        "the number 300 does not fit in 8 bits"
    );
    assert_eq!(
        error("mov rax, ecx"),
        "`mov` cannot take register, register"
    );
    assert_eq!(
        error("mov ah, 1"),
        "`ah`: high-byte registers are not supported; shift the whole register"
    );
    assert_eq!(error("inc [rax]"), "`inc` cannot take memory");
    assert_eq!(error("cpuid rax"), "`cpuid` takes no operands");
}
