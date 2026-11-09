//! Команды процессора x86-64 для ассемблерных вставок (`assembly`): строка в синтаксисе
//! Intel → байты машинного кода и какие регистры общего назначения команда читает и пишет
//! (явно — операндами и неявно — как `cpuid`, `rdmsr`, сдвиг на `cl`).
//!
//! По этим наборам проверка типов требует, чтобы вставка писала только объявленные
//! регистры (`out`, `inout`, `clobber`) и читала только те, у которых есть значение (`in`,
//! `inout` или записанные раньше командами вставки). Так вставка не может испортить
//! значения, которые компилятор держит в регистрах.
//!
//! Набор команд — то, что нужно ядру и драйверам (особые регистры, порты, таблицы
//! дескрипторов, барьеры, счётчики), и простые действия над регистрами. Меток и переходов
//! нет: ветвления и циклы пишутся на самом Flick. Операнды памяти — `[регистр]` и
//! `[регистр ± смещение]`; `rsp` и `rbp` (стек и кадр) принадлежат компилятору и в
//! командах не встречаются.

/// Регистры общего назначения в порядке их номеров в кодировании x86-64.
pub const REGISTER_NAMES: [&str; 16] = [
    "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13",
    "r14", "r15",
];

const STACK_POINTER: u8 = 4;
const FRAME_POINTER: u8 = 5;
const ACCUMULATOR: u8 = 0;
const COUNTER: u8 = 1;
const DATA: u8 = 2;
const BASE: u8 = 3;
const RCX_FOR_SYSCALL: u8 = 1;
const R11: u8 = 11;

/// Номер 64-битного регистра общего назначения по имени (`rax` → 0, `r15` → 15).
pub fn register_number(name: &str) -> Option<u8> {
    REGISTER_NAMES
        .iter()
        .position(|known| *known == name)
        .map(|number| number as u8)
}

/// Набор регистров общего назначения (бит — номер регистра).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RegisterSet(u16);

impl RegisterSet {
    pub fn of(registers: &[u8]) -> RegisterSet {
        let mut set = RegisterSet::default();
        for register in registers {
            set.insert(*register);
        }
        set
    }

    pub fn insert(&mut self, register: u8) {
        self.0 |= 1 << register;
    }

    pub fn contains(self, register: u8) -> bool {
        self.0 & (1 << register) != 0
    }

    pub fn union(self, other: RegisterSet) -> RegisterSet {
        RegisterSet(self.0 | other.0)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Номера регистров по возрастанию.
    pub fn registers(self) -> impl Iterator<Item = u8> {
        (0..16u8).filter(move |register| self.contains(*register))
    }
}

/// Собранная команда.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub bytes: Vec<u8>,
    /// Регистры, значения которых команда использует.
    pub reads: RegisterSet,
    /// Регистры, которые команда меняет (целиком или частью).
    pub writes: RegisterSet,
}

/// Собирает одну команду (`"rdmsr"`, `"mov cr3, rax"`, `"out dx, al"`).
pub fn assemble(text: &str) -> Result<Command, String> {
    let text = text.trim().to_ascii_lowercase();
    let (mnemonic, rest) = match text.split_once(char::is_whitespace) {
        Some((mnemonic, rest)) => (mnemonic, rest.trim()),
        None => (text.as_str(), ""),
    };
    if mnemonic.is_empty() {
        return Err("the command is empty".to_string());
    }
    let operands = if rest.is_empty() {
        Vec::new()
    } else {
        let parsed = rest
            .split(',')
            .map(|operand| parse_operand(operand.trim()))
            .collect::<Result<Vec<_>, _>>();
        match parsed {
            Ok(operands) => operands,
            // Неизвестная команда важнее непонятного операнда (`jmp метка`).
            Err(error) => {
                return match Builder::default().encode(mnemonic, &[]) {
                    Err(unknown) if unknown.starts_with("unknown command") => Err(unknown),
                    _ => Err(error),
                };
            }
        }
    };
    let mut command = Builder::default();
    command.encode(mnemonic, &operands)?;
    Ok(Command {
        bytes: command.bytes,
        reads: command.reads,
        writes: command.writes,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Width {
    Byte,
    Word,
    Double,
    Quad,
}

impl Width {
    fn bits(self) -> u32 {
        match self {
            Width::Byte => 8,
            Width::Word => 16,
            Width::Double => 32,
            Width::Quad => 64,
        }
    }

    /// Помещается ли число в поле такой ширины (со знаком или без).
    fn holds(self, value: i64) -> bool {
        match self {
            Width::Byte => (-128..=255).contains(&value),
            Width::Word => (-32768..=65535).contains(&value),
            Width::Double => (i64::from(i32::MIN)..=i64::from(u32::MAX)).contains(&value),
            Width::Quad => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Register {
    number: u8,
    width: Width,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Memory {
    base: u8,
    displacement: i32,
    /// `byte ptr`, `qword ptr`… — если ширину не задаёт регистр команды.
    size: Option<Width>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operand {
    Register(Register),
    Control(u8),
    Memory(Memory),
    Immediate(i64),
}

/// Регистр или память — операнд `r/m` кодирования.
#[derive(Debug, Clone, Copy)]
enum Place {
    Register(u8),
    Memory(Memory),
}

fn parse_operand(text: &str) -> Result<Operand, String> {
    if text.is_empty() {
        return Err("an operand is missing".to_string());
    }
    let (size, rest) = memory_size_prefix(text);
    if rest.starts_with('[') {
        let inner = rest
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'))
            .ok_or_else(|| format!("`{text}` is not a memory operand: write `[register]`"))?;
        return Ok(Operand::Memory(parse_memory(inner.trim(), size)?));
    }
    if size.is_some() {
        return Err(format!("`{text}`: `ptr` goes before a memory operand"));
    }
    if let Some(register) = parse_register(text)? {
        return Ok(Operand::Register(register));
    }
    if let Some(number) = text.strip_prefix("cr") {
        return match number {
            "0" | "2" | "3" | "4" | "8" => Ok(Operand::Control(number.parse().unwrap_or(0))),
            _ => Err(format!("unknown control register `{text}`")),
        };
    }
    match parse_number(text) {
        Some(value) => Ok(Operand::Immediate(value)),
        None => Err(format!("unknown operand `{text}`")),
    }
}

fn memory_size_prefix(text: &str) -> (Option<Width>, &str) {
    for (name, width) in [
        ("byte", Width::Byte),
        ("word", Width::Word),
        ("dword", Width::Double),
        ("qword", Width::Quad),
    ] {
        if let Some(rest) = text.strip_prefix(name)
            && let Some(rest) = rest.trim_start().strip_prefix("ptr")
        {
            return (Some(width), rest.trim_start());
        }
    }
    (None, text)
}

fn parse_memory(inner: &str, size: Option<Width>) -> Result<Memory, String> {
    let (base_text, displacement) = match inner.find(['+', '-']) {
        Some(sign) => {
            let number = parse_number(inner[sign + 1..].trim())
                .ok_or_else(|| format!("`[{inner}]`: the offset must be a number"))?;
            let number = if inner.as_bytes()[sign] == b'-' {
                -number
            } else {
                number
            };
            let number = i32::try_from(number)
                .map_err(|_| format!("`[{inner}]`: the offset does not fit in 32 bits"))?;
            (inner[..sign].trim(), number)
        }
        None => (inner, 0),
    };
    let base = match parse_register(base_text)? {
        Some(Register {
            number,
            width: Width::Quad,
        }) => number,
        _ => {
            return Err(format!(
                "`[{inner}]`: the address is a 64-bit register, optionally with an offset"
            ));
        }
    };
    Ok(Memory {
        base,
        displacement,
        size,
    })
}

/// Регистр общего назначения по имени; `rsp`, `rbp` и их части — ошибка.
fn parse_register(name: &str) -> Result<Option<Register>, String> {
    const DOUBLE: [&str; 8] = ["eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi"];
    const WORD: [&str; 8] = ["ax", "cx", "dx", "bx", "sp", "bp", "si", "di"];
    const BYTE: [&str; 8] = ["al", "cl", "dl", "bl", "spl", "bpl", "sil", "dil"];
    if matches!(name, "ah" | "ch" | "dh" | "bh") {
        return Err(format!(
            "`{name}`: high-byte registers are not supported; shift the whole register"
        ));
    }
    let found = |table: &[&str; 8], width| {
        table
            .iter()
            .position(|known| *known == name)
            .map(|number| Register {
                number: number as u8,
                width,
            })
    };
    let register = register_number(name)
        .map(|number| Register {
            number,
            width: Width::Quad,
        })
        .or_else(|| found(&DOUBLE, Width::Double))
        .or_else(|| found(&WORD, Width::Word))
        .or_else(|| found(&BYTE, Width::Byte))
        .or_else(|| {
            let number = name.strip_prefix('r')?;
            let (digits, width) = match number.as_bytes().last()? {
                b'd' => (&number[..number.len() - 1], Width::Double),
                b'w' => (&number[..number.len() - 1], Width::Word),
                b'b' => (&number[..number.len() - 1], Width::Byte),
                _ => return None,
            };
            let number: u8 = digits.parse().ok()?;
            (8..16)
                .contains(&number)
                .then_some(Register { number, width })
        });
    match register {
        Some(register) if matches!(register.number, STACK_POINTER | FRAME_POINTER) => Err(format!(
            "`{name}` belongs to the compiler (the stack and the frame)"
        )),
        other => Ok(other),
    }
}

fn parse_number(text: &str) -> Option<i64> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, text),
    };
    let digits = digits.replace('_', "");
    let value = if let Some(hexadecimal) = digits.strip_prefix("0x") {
        u64::from_str_radix(hexadecimal, 16).ok()? as i64
    } else {
        digits.parse::<u64>().ok()? as i64
    };
    Some(if negative {
        value.wrapping_neg()
    } else {
        value
    })
}

#[derive(Default)]
struct Builder {
    bytes: Vec<u8>,
    reads: RegisterSet,
    writes: RegisterSet,
}

/// Номер в поле `/digit` и код операции «r/m, reg» у восьми действий `add`…`cmp`.
fn arithmetic_index(mnemonic: &str) -> Option<u8> {
    Some(match mnemonic {
        "add" => 0,
        "or" => 1,
        "adc" => 2,
        "sbb" => 3,
        "and" => 4,
        "sub" => 5,
        "xor" => 6,
        "cmp" => 7,
        _ => return None,
    })
}

fn shift_index(mnemonic: &str) -> Option<u8> {
    Some(match mnemonic {
        "rol" => 0,
        "ror" => 1,
        "shl" | "sal" => 4,
        "shr" => 5,
        "sar" => 7,
        _ => return None,
    })
}

impl Builder {
    fn read(&mut self, registers: &[u8]) {
        for register in registers {
            self.reads.insert(*register);
        }
    }

    fn write(&mut self, registers: &[u8]) {
        for register in registers {
            self.writes.insert(*register);
        }
    }

    /// Регистр адреса памяти команда читает.
    fn read_place(&mut self, place: Place) {
        match place {
            Place::Register(register) => self.read(&[register]),
            Place::Memory(memory) => self.read(&[memory.base]),
        }
    }

    fn encode(&mut self, mnemonic: &str, operands: &[Operand]) -> Result<(), String> {
        if operands.is_empty()
            && let Some(()) = self.encode_without_operands(mnemonic)
        {
            return Ok(());
        }
        let wrong = || {
            let shapes: Vec<&str> = operands
                .iter()
                .map(|operand| match operand {
                    Operand::Register(_) => "register",
                    Operand::Control(_) => "control register",
                    Operand::Memory(_) => "memory",
                    Operand::Immediate(_) => "number",
                })
                .collect();
            if shapes.is_empty() {
                format!("`{mnemonic}` needs operands")
            } else if Builder::default()
                .encode_without_operands(mnemonic)
                .is_some()
            {
                format!("`{mnemonic}` takes no operands")
            } else {
                format!("`{mnemonic}` cannot take {}", shapes.join(", "))
            }
        };
        if let Some(index) = arithmetic_index(mnemonic) {
            return self
                .arithmetic(mnemonic, index, operands)
                .ok_or_else(wrong)?;
        }
        if let Some(index) = shift_index(mnemonic) {
            return self.shift(index, operands).ok_or_else(wrong)?;
        }
        let encoded = match mnemonic {
            "mov" => self.move_value(operands),
            "test" => self.test(operands),
            "inc" | "dec" | "neg" | "not" => self.unary(mnemonic, operands),
            "bswap" => self.byte_swap(operands),
            "xchg" => self.exchange(operands),
            "lea" => self.load_address(operands),
            "popcnt" | "lzcnt" | "tzcnt" => self.count_bits(mnemonic, operands),
            "movzx" | "movsx" | "movsxd" => self.extend(mnemonic, operands),
            "rdrand" | "rdseed" => self.random(mnemonic, operands),
            "push" | "pop" => self.stack(mnemonic, operands),
            "in" => self.port_in(operands),
            "out" => self.port_out(operands),
            "lgdt" | "lidt" | "sgdt" | "sidt" | "invlpg" | "clflush" => {
                self.memory_only(mnemonic, operands)
            }
            "ltr" | "lldt" => self.segment_selector(mnemonic, operands),
            _ if Builder::default()
                .encode_without_operands(mnemonic)
                .is_some() =>
            {
                None
            }
            _ => return Err(format!("unknown command `{mnemonic}`")),
        };
        encoded.ok_or_else(wrong)?
    }

    /// Команды без операндов; `None` — такой нет.
    fn encode_without_operands(&mut self, mnemonic: &str) -> Option<()> {
        let (bytes, reads, writes): (&[u8], &[u8], &[u8]) = match mnemonic {
            "nop" => (&[0x90], &[], &[]),
            "pause" => (&[0xF3, 0x90], &[], &[]),
            "cli" => (&[0xFA], &[], &[]),
            "sti" => (&[0xFB], &[], &[]),
            "hlt" => (&[0xF4], &[], &[]),
            "cld" => (&[0xFC], &[], &[]),
            "std" => (&[0xFD], &[], &[]),
            "int3" => (&[0xCC], &[], &[]),
            "ud2" => (&[0x0F, 0x0B], &[], &[]),
            "clts" => (&[0x0F, 0x06], &[], &[]),
            "wbinvd" => (&[0x0F, 0x09], &[], &[]),
            "lfence" => (&[0x0F, 0xAE, 0xE8], &[], &[]),
            "mfence" => (&[0x0F, 0xAE, 0xF0], &[], &[]),
            "sfence" => (&[0x0F, 0xAE, 0xF8], &[], &[]),
            "pushfq" => (&[0x9C], &[], &[]),
            "popfq" => (&[0x9D], &[], &[]),
            "swapgs" => (&[0x0F, 0x01, 0xF8], &[], &[]),
            "iretq" => (&[0x48, 0xCF], &[], &[]),
            "cpuid" => (
                &[0x0F, 0xA2],
                &[ACCUMULATOR, COUNTER],
                &[ACCUMULATOR, BASE, COUNTER, DATA],
            ),
            "rdtsc" => (&[0x0F, 0x31], &[], &[ACCUMULATOR, DATA]),
            "rdtscp" => (&[0x0F, 0x01, 0xF9], &[], &[ACCUMULATOR, DATA, COUNTER]),
            "rdmsr" => (&[0x0F, 0x32], &[COUNTER], &[ACCUMULATOR, DATA]),
            "wrmsr" => (&[0x0F, 0x30], &[COUNTER, ACCUMULATOR, DATA], &[]),
            "rdpmc" => (&[0x0F, 0x33], &[COUNTER], &[ACCUMULATOR, DATA]),
            "xgetbv" => (&[0x0F, 0x01, 0xD0], &[COUNTER], &[ACCUMULATOR, DATA]),
            "xsetbv" => (&[0x0F, 0x01, 0xD1], &[COUNTER, ACCUMULATOR, DATA], &[]),
            "monitor" => (&[0x0F, 0x01, 0xC8], &[ACCUMULATOR, COUNTER, DATA], &[]),
            "mwait" => (&[0x0F, 0x01, 0xC9], &[ACCUMULATOR, COUNTER], &[]),
            "syscall" => (&[0x0F, 0x05], &[], &[RCX_FOR_SYSCALL, R11]),
            "sysretq" => (&[0x48, 0x0F, 0x07], &[RCX_FOR_SYSCALL, R11], &[]),
            _ => return None,
        };
        self.bytes.extend_from_slice(bytes);
        self.read(reads);
        self.write(writes);
        Some(())
    }

    /// Префиксы, REX, код операции и ModRM (с SIB и смещением) для операнда `r/m`.
    /// `reg` — поле reg (регистр или `/digit`), `width` — ширина действия (66 и REX.W),
    /// `byte_registers` — номера регистров-байтов среди операндов (`sil` требует REX).
    #[allow(clippy::too_many_arguments)]
    fn emit(
        &mut self,
        mandatory_prefix: Option<u8>,
        width: Width,
        opcode: &[u8],
        reg: u8,
        place: Place,
        byte_registers: &[u8],
    ) {
        if width == Width::Word {
            self.bytes.push(0x66);
        }
        if let Some(prefix) = mandatory_prefix {
            self.bytes.push(prefix);
        }
        let base = match place {
            Place::Register(register) => register,
            Place::Memory(memory) => memory.base,
        };
        let mut rex = 0x40;
        if width == Width::Quad {
            rex |= 0x08;
        }
        if reg >= 8 {
            rex |= 0x04;
        }
        if base >= 8 {
            rex |= 0x01;
        }
        let needs_rex = rex != 0x40
            || byte_registers
                .iter()
                .any(|register| (4..8).contains(register));
        if needs_rex {
            self.bytes.push(rex);
        }
        self.bytes.extend_from_slice(opcode);
        match place {
            Place::Register(register) => {
                self.bytes.push(0xC0 | ((reg & 7) << 3) | (register & 7));
            }
            Place::Memory(memory) => self.emit_memory(reg, memory),
        }
    }

    fn emit_memory(&mut self, reg: u8, memory: Memory) {
        let base = memory.base & 7;
        let displacement = memory.displacement;
        // `[r13]` без смещения значит адрес от `rip`: у такой базы смещение 0 пишется явно.
        let mode = if displacement == 0 && base != 5 {
            0b00
        } else if i8::try_from(displacement).is_ok() {
            0b01
        } else {
            0b10
        };
        self.bytes.push((mode << 6) | ((reg & 7) << 3) | base);
        if base == 4 {
            // `r12` (как `rsp`) — через SIB без индекса.
            self.bytes.push(0x24);
        }
        match mode {
            0b01 => self.bytes.push(displacement as i8 as u8),
            0b10 => self.bytes.extend_from_slice(&displacement.to_le_bytes()),
            _ => {}
        }
    }

    fn immediate(&mut self, value: i64, width: Width) {
        let bytes = value.to_le_bytes();
        let count = match width {
            Width::Byte => 1,
            Width::Word => 2,
            Width::Double | Width::Quad => 4,
        };
        self.bytes.extend_from_slice(&bytes[..count]);
    }

    /// Ширина операнда памяти: задана `ptr` или регистром команды (они должны совпасть).
    fn memory_width(memory: Memory, other: Option<Width>) -> Option<Width> {
        match (memory.size, other) {
            (Some(size), Some(width)) => (size == width).then_some(width),
            (Some(size), None) => Some(size),
            (None, width) => width,
        }
    }

    fn arithmetic(
        &mut self,
        mnemonic: &str,
        index: u8,
        operands: &[Operand],
    ) -> Option<Result<(), String>> {
        let is_compare = mnemonic == "cmp";
        match operands {
            [Operand::Register(target), Operand::Register(source)]
                if target.width == source.width =>
            {
                let opcode = index * 8 + if target.width == Width::Byte { 0 } else { 1 };
                self.emit(
                    None,
                    target.width,
                    &[opcode],
                    source.number,
                    Place::Register(target.number),
                    &byte_numbers(&[*target, *source]),
                );
                // `xor eax, eax` и `sub eax, eax` значения не читают.
                if !(target.number == source.number && matches!(mnemonic, "xor" | "sub")) {
                    self.read(&[target.number, source.number]);
                }
                if !is_compare {
                    self.write(&[target.number]);
                }
            }
            [Operand::Register(target), Operand::Memory(memory)] => {
                Builder::memory_width(*memory, Some(target.width))?;
                let opcode = index * 8 + if target.width == Width::Byte { 2 } else { 3 };
                self.emit(
                    None,
                    target.width,
                    &[opcode],
                    target.number,
                    Place::Memory(*memory),
                    &byte_numbers(&[*target]),
                );
                self.read(&[target.number, memory.base]);
                if !is_compare {
                    self.write(&[target.number]);
                }
            }
            [Operand::Memory(memory), Operand::Register(source)] => {
                Builder::memory_width(*memory, Some(source.width))?;
                let opcode = index * 8 + if source.width == Width::Byte { 0 } else { 1 };
                self.emit(
                    None,
                    source.width,
                    &[opcode],
                    source.number,
                    Place::Memory(*memory),
                    &byte_numbers(&[*source]),
                );
                self.read(&[source.number, memory.base]);
            }
            [
                target @ (Operand::Register(_) | Operand::Memory(_)),
                Operand::Immediate(value),
            ] => {
                let (place, width) = place_and_width(*target)?;
                if let Err(error) = check_immediate(*value, width) {
                    return Some(Err(error));
                }
                let small = width != Width::Byte && i8::try_from(*value).is_ok();
                let opcode = match (width, small) {
                    (Width::Byte, _) => 0x80,
                    (_, true) => 0x83,
                    (_, false) => 0x81,
                };
                self.emit(None, width, &[opcode], index, place, &place_bytes(*target));
                self.immediate(*value, if small { Width::Byte } else { width });
                self.read_place(place);
                if let (Place::Register(register), false) = (place, is_compare) {
                    self.write(&[register]);
                }
            }
            _ => return None,
        }
        Some(Ok(()))
    }

    fn shift(&mut self, index: u8, operands: &[Operand]) -> Option<Result<(), String>> {
        let [target, count] = operands else {
            return None;
        };
        let (place, width) = place_and_width(*target)?;
        let byte = width == Width::Byte;
        match count {
            Operand::Immediate(value) => {
                if !(0..64).contains(value) {
                    return Some(Err(format!("a shift count is 0…63, not {value}")));
                }
                let opcode = if byte { 0xC0 } else { 0xC1 };
                self.emit(None, width, &[opcode], index, place, &place_bytes(*target));
                self.bytes.push(*value as u8);
            }
            Operand::Register(Register {
                number: COUNTER,
                width: Width::Byte,
            }) => {
                let opcode = if byte { 0xD2 } else { 0xD3 };
                self.emit(None, width, &[opcode], index, place, &place_bytes(*target));
                self.read(&[COUNTER]);
            }
            _ => return None,
        }
        self.read_place(place);
        if let Place::Register(register) = place {
            self.write(&[register]);
        }
        Some(Ok(()))
    }

    fn move_value(&mut self, operands: &[Operand]) -> Option<Result<(), String>> {
        match operands {
            [Operand::Register(target), Operand::Register(source)]
                if target.width == source.width =>
            {
                let opcode = if target.width == Width::Byte {
                    0x88
                } else {
                    0x89
                };
                self.emit(
                    None,
                    target.width,
                    &[opcode],
                    source.number,
                    Place::Register(target.number),
                    &byte_numbers(&[*target, *source]),
                );
                self.read(&[source.number]);
                self.write(&[target.number]);
            }
            [Operand::Register(target), Operand::Memory(memory)] => {
                Builder::memory_width(*memory, Some(target.width))?;
                let opcode = if target.width == Width::Byte {
                    0x8A
                } else {
                    0x8B
                };
                self.emit(
                    None,
                    target.width,
                    &[opcode],
                    target.number,
                    Place::Memory(*memory),
                    &byte_numbers(&[*target]),
                );
                self.read(&[memory.base]);
                self.write(&[target.number]);
            }
            [Operand::Memory(memory), Operand::Register(source)] => {
                Builder::memory_width(*memory, Some(source.width))?;
                let opcode = if source.width == Width::Byte {
                    0x88
                } else {
                    0x89
                };
                self.emit(
                    None,
                    source.width,
                    &[opcode],
                    source.number,
                    Place::Memory(*memory),
                    &byte_numbers(&[*source]),
                );
                self.read(&[source.number, memory.base]);
            }
            [Operand::Register(target), Operand::Immediate(value)] => {
                if target.width != Width::Quad
                    && let Err(error) = check_immediate(*value, target.width)
                {
                    return Some(Err(error));
                }
                let number = target.number;
                if target.width == Width::Quad && i32::try_from(*value).is_ok() {
                    // `mov r64, imm32` со знаком — 7 байтов вместо 10.
                    self.emit(None, Width::Quad, &[0xC7], 0, Place::Register(number), &[]);
                    self.immediate(*value, Width::Double);
                } else {
                    if target.width == Width::Word {
                        self.bytes.push(0x66);
                    }
                    let mut rex = 0x40;
                    if target.width == Width::Quad {
                        rex |= 0x08;
                    }
                    if number >= 8 {
                        rex |= 0x01;
                    }
                    if rex != 0x40 || (target.width == Width::Byte && (4..8).contains(&number)) {
                        self.bytes.push(rex);
                    }
                    let base = if target.width == Width::Byte {
                        0xB0
                    } else {
                        0xB8
                    };
                    self.bytes.push(base + (number & 7));
                    match target.width {
                        Width::Quad => self.bytes.extend_from_slice(&value.to_le_bytes()),
                        width => self.immediate(*value, width),
                    }
                }
                self.write(&[number]);
            }
            [Operand::Memory(memory), Operand::Immediate(value)] => {
                let width = memory.size?;
                if let Err(error) = check_immediate(*value, width) {
                    return Some(Err(error));
                }
                let opcode = if width == Width::Byte { 0xC6 } else { 0xC7 };
                self.emit(None, width, &[opcode], 0, Place::Memory(*memory), &[]);
                self.immediate(*value, width);
                self.read(&[memory.base]);
            }
            [
                Operand::Register(Register {
                    number,
                    width: Width::Quad,
                }),
                Operand::Control(control),
            ] => {
                self.emit(
                    None,
                    Width::Double,
                    &[0x0F, 0x20],
                    *control,
                    Place::Register(*number),
                    &[],
                );
                self.write(&[*number]);
            }
            [
                Operand::Control(control),
                Operand::Register(Register {
                    number,
                    width: Width::Quad,
                }),
            ] => {
                self.emit(
                    None,
                    Width::Double,
                    &[0x0F, 0x22],
                    *control,
                    Place::Register(*number),
                    &[],
                );
                self.read(&[*number]);
            }
            _ => return None,
        }
        Some(Ok(()))
    }

    fn test(&mut self, operands: &[Operand]) -> Option<Result<(), String>> {
        match operands {
            [
                target @ (Operand::Register(_) | Operand::Memory(_)),
                Operand::Register(source),
            ] => {
                let (place, width) = place_and_width_with(*target, Some(source.width))?;
                if width != source.width {
                    return None;
                }
                let opcode = if width == Width::Byte { 0x84 } else { 0x85 };
                let mut bytes = place_bytes(*target);
                bytes.extend(byte_numbers(&[*source]));
                self.emit(None, width, &[opcode], source.number, place, &bytes);
                self.read_place(place);
                self.read(&[source.number]);
            }
            [
                target @ (Operand::Register(_) | Operand::Memory(_)),
                Operand::Immediate(value),
            ] => {
                let (place, width) = place_and_width(*target)?;
                if let Err(error) = check_immediate(*value, width) {
                    return Some(Err(error));
                }
                let opcode = if width == Width::Byte { 0xF6 } else { 0xF7 };
                self.emit(None, width, &[opcode], 0, place, &place_bytes(*target));
                self.immediate(*value, width);
                self.read_place(place);
            }
            _ => return None,
        }
        Some(Ok(()))
    }

    fn unary(&mut self, mnemonic: &str, operands: &[Operand]) -> Option<Result<(), String>> {
        let [target] = operands else {
            return None;
        };
        let (place, width) = place_and_width(*target)?;
        let byte = width == Width::Byte;
        let (opcode, digit) = match mnemonic {
            "inc" => (if byte { 0xFE } else { 0xFF }, 0),
            "dec" => (if byte { 0xFE } else { 0xFF }, 1),
            "not" => (if byte { 0xF6 } else { 0xF7 }, 2),
            _ => (if byte { 0xF6 } else { 0xF7 }, 3),
        };
        self.emit(None, width, &[opcode], digit, place, &place_bytes(*target));
        self.read_place(place);
        if let Place::Register(register) = place {
            self.write(&[register]);
        }
        Some(Ok(()))
    }

    fn byte_swap(&mut self, operands: &[Operand]) -> Option<Result<(), String>> {
        let [Operand::Register(register)] = operands else {
            return None;
        };
        if !matches!(register.width, Width::Double | Width::Quad) {
            return None;
        }
        let mut rex = 0x40;
        if register.width == Width::Quad {
            rex |= 0x08;
        }
        if register.number >= 8 {
            rex |= 0x01;
        }
        if rex != 0x40 {
            self.bytes.push(rex);
        }
        self.bytes
            .extend_from_slice(&[0x0F, 0xC8 + (register.number & 7)]);
        self.read(&[register.number]);
        self.write(&[register.number]);
        Some(Ok(()))
    }

    fn exchange(&mut self, operands: &[Operand]) -> Option<Result<(), String>> {
        let [Operand::Register(first), Operand::Register(second)] = operands else {
            return None;
        };
        if first.width != second.width {
            return None;
        }
        let opcode = if first.width == Width::Byte {
            0x86
        } else {
            0x87
        };
        self.emit(
            None,
            first.width,
            &[opcode],
            second.number,
            Place::Register(first.number),
            &byte_numbers(&[*first, *second]),
        );
        self.read(&[first.number, second.number]);
        self.write(&[first.number, second.number]);
        Some(Ok(()))
    }

    fn load_address(&mut self, operands: &[Operand]) -> Option<Result<(), String>> {
        let [Operand::Register(target), Operand::Memory(memory)] = operands else {
            return None;
        };
        if !matches!(target.width, Width::Double | Width::Quad) || memory.size.is_some() {
            return None;
        }
        self.emit(
            None,
            target.width,
            &[0x8D],
            target.number,
            Place::Memory(*memory),
            &[],
        );
        self.read(&[memory.base]);
        self.write(&[target.number]);
        Some(Ok(()))
    }

    fn count_bits(&mut self, mnemonic: &str, operands: &[Operand]) -> Option<Result<(), String>> {
        let [Operand::Register(target), source] = operands else {
            return None;
        };
        if target.width == Width::Byte {
            return None;
        }
        let (place, width) = place_and_width_with(*source, Some(target.width))?;
        if width != target.width {
            return None;
        }
        let opcode = match mnemonic {
            "popcnt" => 0xB8,
            "lzcnt" => 0xBD,
            _ => 0xBC,
        };
        self.emit(
            Some(0xF3),
            width,
            &[0x0F, opcode],
            target.number,
            place,
            &[],
        );
        self.read_place(place);
        self.write(&[target.number]);
        Some(Ok(()))
    }

    fn extend(&mut self, mnemonic: &str, operands: &[Operand]) -> Option<Result<(), String>> {
        let [Operand::Register(target), source] = operands else {
            return None;
        };
        let (place, source_width) = place_and_width(*source)?;
        let opcode: &[u8] = match (mnemonic, source_width, target.width) {
            ("movzx", Width::Byte, Width::Word | Width::Double | Width::Quad) => &[0x0F, 0xB6],
            ("movzx", Width::Word, Width::Double | Width::Quad) => &[0x0F, 0xB7],
            ("movsx", Width::Byte, Width::Word | Width::Double | Width::Quad) => &[0x0F, 0xBE],
            ("movsx", Width::Word, Width::Double | Width::Quad) => &[0x0F, 0xBF],
            ("movsxd", Width::Double, Width::Quad) => &[0x63],
            _ => return None,
        };
        self.emit(
            None,
            target.width,
            opcode,
            target.number,
            place,
            &place_bytes(*source),
        );
        self.read_place(place);
        self.write(&[target.number]);
        Some(Ok(()))
    }

    fn random(&mut self, mnemonic: &str, operands: &[Operand]) -> Option<Result<(), String>> {
        let [Operand::Register(target)] = operands else {
            return None;
        };
        if target.width == Width::Byte {
            return None;
        }
        let digit = if mnemonic == "rdrand" { 6 } else { 7 };
        self.emit(
            None,
            target.width,
            &[0x0F, 0xC7],
            digit,
            Place::Register(target.number),
            &[],
        );
        self.write(&[target.number]);
        Some(Ok(()))
    }

    /// `push`/`pop` регистра (64 бита). Вставка обязана вернуть стек как был.
    fn stack(&mut self, mnemonic: &str, operands: &[Operand]) -> Option<Result<(), String>> {
        let [
            Operand::Register(Register {
                number,
                width: Width::Quad,
            }),
        ] = operands
        else {
            return None;
        };
        if *number >= 8 {
            self.bytes.push(0x41);
        }
        let base = if mnemonic == "push" { 0x50 } else { 0x58 };
        self.bytes.push(base + (number & 7));
        if mnemonic == "push" {
            self.read(&[*number]);
        } else {
            self.write(&[*number]);
        }
        Some(Ok(()))
    }

    /// `in al|ax|eax, dx|число`.
    fn port_in(&mut self, operands: &[Operand]) -> Option<Result<(), String>> {
        let [Operand::Register(target), port] = operands else {
            return None;
        };
        if target.number != ACCUMULATOR || target.width == Width::Quad {
            return None;
        }
        self.port(target.width, *port, 0xE4, 0xEC)?;
        self.write(&[ACCUMULATOR]);
        Some(Ok(()))
    }

    /// `out dx|число, al|ax|eax`.
    fn port_out(&mut self, operands: &[Operand]) -> Option<Result<(), String>> {
        let [port, Operand::Register(source)] = operands else {
            return None;
        };
        if source.number != ACCUMULATOR || source.width == Width::Quad {
            return None;
        }
        self.port(source.width, *port, 0xE6, 0xEE)?;
        self.read(&[ACCUMULATOR]);
        Some(Ok(()))
    }

    fn port(
        &mut self,
        width: Width,
        port: Operand,
        immediate_opcode: u8,
        dx_opcode: u8,
    ) -> Option<()> {
        let wide = u8::from(width != Width::Byte);
        if width == Width::Word {
            self.bytes.push(0x66);
        }
        match port {
            Operand::Immediate(number) if (0..=255).contains(&number) => {
                self.bytes
                    .extend_from_slice(&[immediate_opcode + wide, number as u8]);
            }
            Operand::Register(Register {
                number: DATA,
                width: Width::Word,
            }) => {
                self.bytes.push(dx_opcode + wide);
                self.read(&[DATA]);
            }
            _ => return None,
        }
        Some(())
    }

    fn memory_only(&mut self, mnemonic: &str, operands: &[Operand]) -> Option<Result<(), String>> {
        let [Operand::Memory(memory)] = operands else {
            return None;
        };
        let (opcode, digit): (&[u8], u8) = match mnemonic {
            "sgdt" => (&[0x0F, 0x01], 0),
            "sidt" => (&[0x0F, 0x01], 1),
            "lgdt" => (&[0x0F, 0x01], 2),
            "lidt" => (&[0x0F, 0x01], 3),
            "invlpg" => (&[0x0F, 0x01], 7),
            _ => (&[0x0F, 0xAE], 7),
        };
        self.emit(
            None,
            Width::Double,
            opcode,
            digit,
            Place::Memory(*memory),
            &[],
        );
        self.read(&[memory.base]);
        Some(Ok(()))
    }

    fn segment_selector(
        &mut self,
        mnemonic: &str,
        operands: &[Operand],
    ) -> Option<Result<(), String>> {
        let [source] = operands else {
            return None;
        };
        let (place, width) = place_and_width_with(*source, Some(Width::Word))?;
        if width != Width::Word {
            return None;
        }
        let digit = if mnemonic == "ltr" { 3 } else { 2 };
        // Ширина селектора — 16 бит без префикса 66.
        self.emit(None, Width::Double, &[0x0F, 0x00], digit, place, &[]);
        self.read_place(place);
        Some(Ok(()))
    }
}

/// Число в поле команды: у 64-битных действий поле — 32 бита со знаком.
fn check_immediate(value: i64, width: Width) -> Result<(), String> {
    match width {
        Width::Quad if i32::try_from(value).is_err() => Err(format!(
            "the number {value} does not fit in 32 bits with a sign (64-bit commands take 32-bit numbers; only `mov` to a register takes 64 bits)"
        )),
        Width::Quad => Ok(()),
        other if other.holds(value) => Ok(()),
        other => Err(format!(
            "the number {value} does not fit in {} bits",
            other.bits()
        )),
    }
}

/// Регистр или память и ширина действия (у памяти — из `ptr`).
fn place_and_width(operand: Operand) -> Option<(Place, Width)> {
    place_and_width_with(operand, None)
}

fn place_and_width_with(operand: Operand, other: Option<Width>) -> Option<(Place, Width)> {
    match operand {
        Operand::Register(register) => Some((Place::Register(register.number), register.width)),
        Operand::Memory(memory) => {
            Some((Place::Memory(memory), Builder::memory_width(memory, other)?))
        }
        _ => None,
    }
}

fn byte_numbers(registers: &[Register]) -> Vec<u8> {
    registers
        .iter()
        .filter(|register| register.width == Width::Byte)
        .map(|register| register.number)
        .collect()
}

fn place_bytes(operand: Operand) -> Vec<u8> {
    match operand {
        Operand::Register(register) => byte_numbers(&[register]),
        _ => Vec::new(),
    }
}
