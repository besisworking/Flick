//! Кодирование команд байт в байт. Ожидаемые байты получены ассемблером GNU (`as`,
//! синтаксис Intel) из текста в первой колонке; скрипт `tests/check_encoding.py` сверяет их
//! заново, если в машине есть `as`.

use x86_code::encoding::{
    ArithmeticOperation as Op, Assembler, Condition, FloatKind, FloatOperation, Memory,
    Register::*, Rounding, Scale, ShiftOperation, UnaryOperation, VectorRegister, Width::*,
};

fn hex(build: &dyn Fn(&mut Assembler)) -> String {
    let mut assembler = Assembler::new();
    build(&mut assembler);
    let code = assembler.finish().expect("no labels");
    code.bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

macro_rules! cases {
    ($( $text:literal, $bytes:literal, $build:expr; )*) => {{
        let cases: Vec<(&str, &str, Box<dyn Fn(&mut Assembler)>)> = vec![
            $( ($text, $bytes, Box::new($build)), )*
        ];
        let mut failures = Vec::new();
        for (text, expected, build) in &cases {
            let actual = hex(build.as_ref());
            if std::env::var_os("FLICK_PRINT_ENCODING").is_some() {
                println!("ENCODING\t{text}\t{actual}");
            }
            if actual != *expected {
                failures.push(format!("{text}: expected {expected}, got {actual}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }};
}

fn x(number: u8) -> VectorRegister {
    VectorRegister(number)
}

#[test]
fn moves() {
    cases! {
        "mov rax, rcx", "4889c8", |a| a.move_register(Quad, Rax, Rcx);
        "mov r9d, eax", "4189c1", |a| a.move_register(Double, R9, Rax);
        "mov cx, r15w", "664489f9", |a| a.move_register(Word, Rcx, R15);
        "mov sil, dl", "4088d6", |a| a.move_register(Byte, Rsi, Rdx);
        "mov eax, 5", "b805000000", |a| a.move_immediate(Rax, 5);
        "mov r10d, 4294967295", "41baffffffff", |a| a.move_immediate(R10, 0xFFFF_FFFF);
        "mov rcx, -2", "48c7c1feffffff", |a| a.move_immediate(Rcx, -2);
        "mov r11, -2", "49c7c3feffffff", |a| a.move_immediate(R11, -2);
        "movabs rdx, 0x123456789", "48ba8967452301000000", |a| a.move_immediate(Rdx, 0x1_2345_6789);
        "movabs r12, 0x8000000000000000", "49bc0000000000000080", |a| a.move_immediate(R12, i64::MIN);
        "mov rax, qword ptr [rbp - 8]", "488b45f8", |a| a.load(Quad, Rax, Memory::at(Rbp, -8));
        "mov rax, qword ptr [rbp]", "488b4500", |a| a.load(Quad, Rax, Memory::at(Rbp, 0));
        "mov rax, qword ptr [r13]", "498b4500", |a| a.load(Quad, Rax, Memory::at(R13, 0));
        "mov rax, qword ptr [rsp]", "488b0424", |a| a.load(Quad, Rax, Memory::at(Rsp, 0));
        "mov rax, qword ptr [r12 + 16]", "498b442410", |a| a.load(Quad, Rax, Memory::at(R12, 16));
        "mov ecx, dword ptr [rbp - 4096]", "8b8d00f0ffff", |a| a.load(Double, Rcx, Memory::at(Rbp, -4096));
        "mov r8w, word ptr [rdi]", "66448b07", |a| a.load(Word, R8, Memory::at(Rdi, 0));
        "mov dil, byte ptr [rax]", "408a38", |a| a.load(Byte, Rdi, Memory::at(Rax, 0));
        "mov rax, qword ptr [rcx + rdx*8 + 8]", "488b44d108", |a| a.load(Quad, Rax, Memory::indexed(Rcx, Rdx, Scale::Eight, 8));
        "mov rax, qword ptr [r9 + r14*4]", "4b8b04b1", |a| a.load(Quad, Rax, Memory::indexed(R9, R14, Scale::Four, 0));
        "mov rax, qword ptr [rbp + r12*1]", "4a8b442500", |a| a.load(Quad, Rax, Memory::indexed(Rbp, R12, Scale::One, 0));
        "mov qword ptr [rsp + 8], rax", "4889442408", |a| a.store(Quad, Memory::at(Rsp, 8), Rax);
        "mov byte ptr [rbx], sil", "408833", |a| a.store(Byte, Memory::at(Rbx, 0), Rsi);
        "mov word ptr [rax + 2], r9w", "6644894802", |a| a.store(Word, Memory::at(Rax, 2), R9);
        "mov qword ptr [rbp - 16], -1", "48c745f0ffffffff", |a| a.store_immediate(Quad, Memory::at(Rbp, -16), -1);
        "mov dword ptr [rax], 1000", "c700e8030000", |a| a.store_immediate(Double, Memory::at(Rax, 0), 1000);
        "mov word ptr [rax], 7", "66c7000700", |a| a.store_immediate(Word, Memory::at(Rax, 0), 7);
        "mov byte ptr [r8], 1", "41c60001", |a| a.store_immediate(Byte, Memory::at(R8, 0), 1);
        "movzx eax, cl", "0fb6c1", |a| a.zero_extend(Byte, Rax, Rcx);
        "movzx eax, sil", "400fb6c6", |a| a.zero_extend(Byte, Rax, Rsi);
        "movzx r8d, word ptr [rax]", "440fb700", |a| a.zero_extend(Word, R8, Memory::at(Rax, 0));
        "{load} mov ecx, ecx", "8bc9", |a| a.zero_extend(Double, Rcx, Rcx);
        "movsx rax, al", "480fbec0", |a| a.sign_extend(Byte, Rax, Rax);
        "movsx rcx, dil", "480fbecf", |a| a.sign_extend(Byte, Rcx, Rdi);
        "movsx rax, word ptr [rbp - 2]", "480fbf45fe", |a| a.sign_extend(Word, Rax, Memory::at(Rbp, -2));
        "movsxd rax, eax", "4863c0", |a| a.sign_extend(Double, Rax, Rax);
        "movsxd r10, r11d", "4d63d3", |a| a.sign_extend(Double, R10, R11);
        "lea rax, [rbp - 24]", "488d45e8", |a| a.load_address(Rax, Memory::at(Rbp, -24));
        "lea r15, [rax + rcx*2 + 300]", "4c8dbc482c010000", |a| a.load_address(R15, Memory::indexed(Rax, Rcx, Scale::Two, 300));
        "cmovl rax, rcx", "480f4cc1", |a| a.conditional_move(Condition::Less, Quad, Rax, Rcx);
        "cmovne r8d, dword ptr [rbp - 8]", "440f4545f8", |a| a.conditional_move(Condition::NotEqual, Double, R8, Memory::at(Rbp, -8));
    }
}

#[test]
fn arithmetic() {
    cases! {
        "add rax, rcx", "4801c8", |a| a.arithmetic(Op::Add, Quad, Rax, Rcx);
        "sub r8, r9", "4d29c8", |a| a.arithmetic(Op::Subtract, Quad, R8, R9);
        "cmp eax, ecx", "39c8", |a| a.arithmetic(Op::Compare, Double, Rax, Rcx);
        "xor eax, eax", "31c0", |a| a.arithmetic(Op::Xor, Double, Rax, Rax);
        "and cl, dl", "20d1", |a| a.arithmetic(Op::And, Byte, Rcx, Rdx);
        "or word ptr [rax], cx", "660908", |a| a.arithmetic(Op::Or, Word, Memory::at(Rax, 0), Rcx);
        "add qword ptr [rbp - 8], rax", "480145f8", |a| a.arithmetic(Op::Add, Quad, Memory::at(Rbp, -8), Rax);
        "adc rax, rdx", "4811d0", |a| a.arithmetic(Op::AddWithCarry, Quad, Rax, Rdx);
        "imul rax, r13, 48", "496bc530", |a| a.multiply_immediate(Quad, Rax, R13, 48);
        "imul ecx, dword ptr [rbp - 8], -3", "6b4df8fd", |a| a.multiply_immediate(Double, Rcx, Memory::at(Rbp, -8), -3);
        "imul r9, rbx, 1000", "4c69cbe8030000", |a| a.multiply_immediate(Quad, R9, Rbx, 1000);
        "add rax, qword ptr [rbp - 16]", "480345f0", |a| a.arithmetic_from(Op::Add, Quad, Rax, Memory::at(Rbp, -16));
        "cmp r11b, byte ptr [rsi]", "443a1e", |a| a.arithmetic_from(Op::Compare, Byte, R11, Memory::at(Rsi, 0));
        "add rsp, 16", "4883c410", |a| a.arithmetic_immediate(Op::Add, Quad, Rsp, 16);
        "sub rsp, 4096", "4881ec00100000", |a| a.arithmetic_immediate(Op::Subtract, Quad, Rsp, 4096);
        "cmp rcx, -1", "4883f9ff", |a| a.arithmetic_immediate(Op::Compare, Quad, Rcx, -1);
        "cmp cx, 1000", "6681f9e803", |a| a.arithmetic_immediate(Op::Compare, Word, Rcx, 1000);
        "and cl, 1", "80e101", |a| a.arithmetic_immediate(Op::And, Byte, Rcx, 1);
        "cmp byte ptr [rbp - 1], 0", "807dff00", |a| a.arithmetic_immediate(Op::Compare, Byte, Memory::at(Rbp, -1), 0);
        "or qword ptr [rsp], 0", "48830c2400", |a| a.arithmetic_immediate(Op::Or, Quad, Memory::at(Rsp, 0), 0);
        "test rax, rax", "4885c0", |a| a.test(Quad, Rax, Rax);
        "test sil, sil", "4084f6", |a| a.test(Byte, Rsi, Rsi);
        "imul rax, rcx", "480fafc1", |a| a.multiply(Quad, Rax, Rcx);
        "imul r9d, dword ptr [rbp - 4]", "440faf4dfc", |a| a.multiply(Double, R9, Memory::at(Rbp, -4));
        "neg rax", "48f7d8", |a| a.unary(UnaryOperation::Negate, Quad, Rax);
        "not ecx", "f7d1", |a| a.unary(UnaryOperation::Not, Double, Rcx);
        "mul rcx", "48f7e1", |a| a.unary(UnaryOperation::MultiplyUnsigned, Quad, Rcx);
        "imul r10", "49f7ea", |a| a.unary(UnaryOperation::MultiplySigned, Quad, R10);
        "div rcx", "48f7f1", |a| a.unary(UnaryOperation::DivideUnsigned, Quad, Rcx);
        "idiv dword ptr [rbp - 8]", "f77df8", |a| a.unary(UnaryOperation::DivideSigned, Double, Memory::at(Rbp, -8));
        "cqo", "4899", |a| a.sign_extend_accumulator(Quad);
        "cdq", "99", |a| a.sign_extend_accumulator(Double);
        "shl rax, cl", "48d3e0", |a| a.shift(ShiftOperation::ShiftLeft, Quad, Rax);
        "sar r8d, cl", "41d3f8", |a| a.shift(ShiftOperation::ShiftRightArithmetic, Double, R8);
        "shr rdx, 63", "48c1ea3f", |a| a.shift_immediate(ShiftOperation::ShiftRightLogical, Quad, Rdx, 63);
        "rol al, 3", "c0c003", |a| a.shift_immediate(ShiftOperation::RotateLeft, Byte, Rax, 3);
        "seto al", "0f90c0", |a| a.set_condition(Condition::Overflow, Rax);
        "setl sil", "400f9cc6", |a| a.set_condition(Condition::Less, Rsi);
        "setne r9b", "410f95c1", |a| a.set_condition(Condition::NotEqual, R9);
        "mov eax, 0; setb al", "b8000000000f92c0", |a| a.set_condition_to_register(Condition::Below, Rax);
        "sete byte ptr [rbp - 1]", "0f9445ff", |a| a.set_condition(Condition::Equal, Memory::at(Rbp, -1));
        "popcnt rax, rcx", "f3480fb8c1", |a| a.count_ones(Quad, Rax, Rcx);
        "popcnt r8w, ax", "66f3440fb8c0", |a| a.count_ones(Word, R8, Rax);
        "lzcnt eax, r9d", "f3410fbdc1", |a| a.count_leading_zeros(Double, Rax, R9);
        "tzcnt rcx, qword ptr [rbp - 8]", "f3480fbc4df8", |a| a.count_trailing_zeros(Quad, Rcx, Memory::at(Rbp, -8));
    }
}

#[test]
fn control_and_system() {
    cases! {
        "call qword ptr [rax]", "ff10", |a| a.call_indirect(Memory::at(Rax, 0));
        "call r11", "41ffd3", |a| a.call_indirect(R11);
        "jmp rax", "ffe0", |a| a.jump_indirect(Rax);
        "ret", "c3", |a| a.return_from_function();
        "push rbp", "55", |a| a.push(Rbp);
        "push r15", "4157", |a| a.push(R15);
        "pop r12", "415c", |a| a.pop(R12);
        "push qword ptr [rbp - 8]", "ff75f8", |a| a.push_memory(Memory::at(Rbp, -8));
        "pop qword ptr [r13 + 512]", "418f8500020000", |a| a.pop_memory(Memory::at(R13, 512));
        "ud2", "0f0b", |a| a.undefined_instruction();
        "bswap eax", "0fc8", |a| a.byte_swap(Double, Rax);
        "bswap r9", "490fc9", |a| a.byte_swap(Quad, R9);
        "rol cx, 8", "66c1c108", |a| a.byte_swap(Word, Rcx);
        "rep movsb", "f3a4", |a| a.repeat_move_bytes();
        "rep stosb", "f3aa", |a| a.repeat_store_bytes();
        "mfence", "0faef0", |a| a.memory_fence();
        "pause", "f390", |a| a.pause();
        "rdtsc", "0f31", |a| a.read_timestamp_counter();
        "lock xadd qword ptr [rdi], rax", "f0480fc107", |a| a.atomic_exchange_add(Quad, Memory::at(Rdi, 0), Rax);
        "lock cmpxchg dword ptr [r8 + 4], ecx", "f0410fb14804", |a| a.atomic_compare_exchange(Double, Memory::at(R8, 4), Rcx);
        "xchg qword ptr [rax], rcx", "488708", |a| a.exchange(Quad, Memory::at(Rax, 0), Rcx);
    }
}

#[test]
fn floats() {
    cases! {
        "vmovss xmm0, dword ptr [rbp - 4]", "c5fa1045fc", |a| a.load_float(FloatKind::Single, x(0), Memory::at(Rbp, -4));
        "vmovsd xmm9, qword ptr [r12]", "c4417b100c24", |a| a.load_float(FloatKind::Double, x(9), Memory::at(R12, 0));
        "vmovss dword ptr [rsp + 8], xmm1", "c5fa114c2408", |a| a.store_float(FloatKind::Single, Memory::at(Rsp, 8), x(1));
        "vmovups xmm2, xmmword ptr [rax]", "c5f81010", |a| a.load_float(FloatKind::PackedSingle, x(2), Memory::at(Rax, 0));
        "{load} vmovaps xmm1, xmm15", "c4c17828cf", |a| a.move_vector(x(1), x(15));
        "vmovdqu xmm6, xmmword ptr [rsp + 32]", "c5fa6f742420", |a| a.load_vector(x(6), Memory::at(Rsp, 32));
        "vmovdqu xmmword ptr [rbp - 160], xmm15", "c57a7fbd60ffffff", |a| a.store_vector(Memory::at(Rbp, -160), x(15));
        "vmovdqu ymm6, ymmword ptr [rsp + 64]", "c5fe6f742440", |a| a.load_wide_vector(x(6), Memory::at(Rsp, 64));
        "vmovdqu ymmword ptr [rsp + 480], ymm15", "c57e7fbc24e0010000", |a| a.store_wide_vector(Memory::at(Rsp, 480), x(15));
        "cld", "fc", |a| a.clear_direction();
        "iretq", "48cf", |a| a.interrupt_return();
        "vmovd xmm0, eax", "c5f96ec0", |a| a.move_to_vector(Double, x(0), Rax);
        "vinsertps xmm1, xmm2, xmm3, 0x10", "c4e36921cb10", |a| a.insert_float_lane(x(1), x(2), x(3), 0, 1, 0);
        "vcmpltss xmm0, xmm7, xmm12", "c4c142c2c401", |a| a.compare_floats_to_mask(FloatKind::Single, x(0), x(7), x(12), 1);
        "vcmpneqsd xmm3, xmm1, xmm2", "c5f3c2da04", |a| a.compare_floats_to_mask(FloatKind::Double, x(3), x(1), x(2), 4);
        "vblendvps xmm9, xmm1, xmm2, xmm0", "c463714aca00", |a| a.blend_floats(FloatKind::Single, x(9), x(1), x(2), x(0));
        "vblendvpd xmm3, xmm14, xmm15, xmm2", "c4c3094bdf20", |a| a.blend_floats(FloatKind::Double, x(3), x(14), x(15), x(2));
        "vinsertps xmm12, xmm9, xmm14, 0x4e", "c4433121e64e", |a| a.insert_float_lane(x(12), x(9), x(14), 1, 0, 14);
        "vinsertps xmm6, xmm6, dword ptr [rax + 8], 0x20", "c4e34921700820", |a| a.insert_float_lane_from_memory(x(6), x(6), Memory::at(Rax, 8), 2, 0);
        "vinsertps xmm12, xmm0, dword ptr [r13 + 24], 0x28", "c4437921651828", |a| a.insert_float_lane_from_memory(x(12), x(0), Memory::at(R13, 24), 2, 8);
        "vextractps dword ptr [rdi + 8], xmm9, 2", "c46379174f0802", |a| a.extract_float_lane_to_memory(Memory::at(Rdi, 8), x(9), 2);
        "vextractps dword ptr [rsp + 40], xmm3, 2", "c4e379175c242802", |a| a.extract_float_lane_to_memory(Memory::at(Rsp, 40), x(3), 2);
        "vmovq xmm3, r10", "c4c1f96eda", |a| a.move_to_vector(Quad, x(3), R10);
        "vmovd ecx, xmm2", "c5f97ed1", |a| a.move_from_vector(Double, Rcx, x(2));
        "vmovq r8, xmm12", "c441f97ee0", |a| a.move_from_vector(Quad, R8, x(12));
        "vaddss xmm0, xmm1, xmm2", "c5f258c2", |a| a.float_operation(FloatOperation::Add, FloatKind::Single, x(0), x(1), x(2));
        "vmulsd xmm8, xmm9, xmm10", "c4413359c2", |a| a.float_operation(FloatOperation::Multiply, FloatKind::Double, x(8), x(9), x(10));
        "vsubps xmm1, xmm2, xmmword ptr [rax]", "c5e85c08", |a| a.float_operation(FloatOperation::Subtract, FloatKind::PackedSingle, x(1), x(2), Memory::at(Rax, 0));
        "vdivsd xmm0, xmm0, qword ptr [rbp - 8]", "c5fb5e45f8", |a| a.float_operation(FloatOperation::Divide, FloatKind::Double, x(0), x(0), Memory::at(Rbp, -8));
        "vsqrtss xmm0, xmm0, xmm1", "c5fa51c1", |a| a.float_operation(FloatOperation::SquareRoot, FloatKind::Single, x(0), x(0), x(1));
        "vxorps xmm3, xmm3, xmm3", "c5e057db", |a| a.zero_vector(x(3));
        "vandpd xmm0, xmm0, xmm1", "c5f954c1", |a| a.float_operation(FloatOperation::And, FloatKind::PackedDouble, x(0), x(0), x(1));
        "vminss xmm0, xmm1, xmm2", "c5f25dc2", |a| a.float_operation(FloatOperation::Minimum, FloatKind::Single, x(0), x(1), x(2));
        "vucomiss xmm0, xmm1", "c5f82ec1", |a| a.compare_floats(FloatKind::Single, x(0), x(1));
        "vucomisd xmm11, xmm2", "c5792eda", |a| a.compare_floats(FloatKind::Double, x(11), x(2));
        "vcvtsi2ss xmm0, xmm0, eax", "c5fa2ac0", |a| a.integer_to_float(FloatKind::Single, Double, x(0), Rax);
        "vcvtsi2sd xmm1, xmm1, r9", "c4c1f32ac9", |a| a.integer_to_float(FloatKind::Double, Quad, x(1), R9);
        "vcvttss2si eax, xmm0", "c5fa2cc0", |a| a.float_to_integer(FloatKind::Single, Double, Rax, x(0));
        "vcvttsd2si r10, xmm14", "c441fb2cd6", |a| a.float_to_integer(FloatKind::Double, Quad, R10, x(14));
        "vcvtss2sd xmm0, xmm1, xmm1", "c5f25ac1", |a| a.convert_float(FloatKind::Single, x(0), x(1));
        "vcvtsd2ss xmm2, xmm2, xmm2", "c5eb5ad2", |a| a.convert_float(FloatKind::Double, x(2), x(2));
        "vroundss xmm0, xmm1, xmm1, 9", "c4e3710ac109", |a| a.round_float(FloatKind::Single, Rounding::Down, x(0), x(1));
        "vroundsd xmm5, xmm5, xmm5, 11", "c4e3510bed0b", |a| a.round_float(FloatKind::Double, Rounding::TowardZero, x(5), x(5));
        "vfmadd231ss xmm0, xmm1, xmm2", "c4e271b9c2", |a| a.fused_multiply_add(FloatKind::Single, x(0), x(1), x(2));
        "vfmadd231sd xmm0, xmm1, xmm2", "c4e2f1b9c2", |a| a.fused_multiply_add(FloatKind::Double, x(0), x(1), x(2));
    }
}

#[test]
fn jumps_reach_their_labels() {
    let mut assembler = Assembler::new();
    let start = assembler.new_label();
    let end = assembler.new_label();
    assembler.bind(start);
    assembler.jump_if(Condition::Equal, end); // 0f 84 rel32: вперёд — всегда длинный
    assembler.jump(start); // назад и близко — короткий: eb f8
    assembler.bind(end);
    assembler.return_from_function();
    let code = assembler.finish().unwrap();
    assert_eq!(code.bytes, [0x0F, 0x84, 0x02, 0, 0, 0, 0xEB, 0xF8, 0xC3]);
}

#[test]
fn labels_in_memory_operands_count_from_the_end_of_the_instruction() {
    let mut assembler = Assembler::new();
    let data = assembler.new_label();
    // cmp dword ptr [rip + data], 5: после смещения ещё 1 байт числа.
    assembler.arithmetic_immediate(Op::Compare, Double, Memory::label(data), 5);
    assembler.bind(data);
    let code = assembler.finish().unwrap();
    assert_eq!(code.bytes, [0x83, 0x3D, 0, 0, 0, 0, 0x05]);
}

#[test]
fn a_jump_to_an_unbound_label_is_an_error() {
    let mut assembler = Assembler::new();
    let nowhere = assembler.new_label();
    assembler.jump(nowhere);
    assert!(assembler.finish().is_err());
}
