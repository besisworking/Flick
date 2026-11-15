//! Кодирование команд x86-64: из вызова `assembler.add(...)` — байты команды.
//!
//! Здесь нет никакого выбора «как перевести программу» — только точное кодирование команд
//! процессора (префиксы, REX, ModRM, SIB, VEX, смещения и непосредственные числа). Каждая
//! команда проверена тестом байт в байт против ассемблера GNU (`as`).
//!
//! Ссылки бывают двух видов:
//! - **метка** (`Label`) — место внутри того же куска кода: переходы и данные функции;
//!   разрешаются в `finish`;
//! - **символ** (`Symbol`) — место вне куска: другая функция, данные программы, ячейка с
//!   адресом функции среды выполнения. Остаются перемещениями (`Relocation`), их разрешает
//!   сборщик программы, когда знает, где что лежит.

/// Регистр общего назначения. Номер — как в кодировании команд (0–15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Register {
    Rax = 0,
    Rcx = 1,
    Rdx = 2,
    Rbx = 3,
    Rsp = 4,
    Rbp = 5,
    Rsi = 6,
    Rdi = 7,
    R8 = 8,
    R9 = 9,
    R10 = 10,
    R11 = 11,
    R12 = 12,
    R13 = 13,
    R14 = 14,
    R15 = 15,
}

impl Register {
    pub fn number(self) -> u8 {
        self as u8
    }

    /// Младшие три бита номера (поле ModRM или SIB).
    fn low_bits(self) -> u8 {
        self as u8 & 7
    }

    /// Нужен ли бит расширения REX (регистры r8–r15).
    fn is_extended(self) -> bool {
        self as u8 >= 8
    }
}

/// Регистр SIMD: `xmm0`–`xmm15` (128 бит) или `ymm0`–`ymm15` (256 бит) — смотря по команде.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VectorRegister(pub u8);

/// Ширина данных команды.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Width {
    Byte,
    Word,
    Double,
    Quad,
}

impl Width {
    pub fn bytes(self) -> u32 {
        match self {
            Width::Byte => 1,
            Width::Word => 2,
            Width::Double => 4,
            Width::Quad => 8,
        }
    }

    /// Ширина целого из стольких битов (8, 16, 32 или 64).
    pub fn of_bits(bits: u32) -> Option<Width> {
        Some(match bits {
            8 => Width::Byte,
            16 => Width::Word,
            32 => Width::Double,
            64 => Width::Quad,
            _ => return None,
        })
    }
}

/// Множитель номера в адресе `[база + номер × множитель + смещение]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scale {
    One = 0,
    Two = 1,
    Four = 2,
    Eight = 3,
}

impl Scale {
    /// Множитель для элемента такого размера (1, 2, 4 или 8 байт).
    pub fn of_size(size: u64) -> Option<Scale> {
        Some(match size {
            1 => Scale::One,
            2 => Scale::Two,
            4 => Scale::Four,
            8 => Scale::Eight,
            _ => return None,
        })
    }
}

/// Место внутри куска кода (переход, данные функции).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Label(u32);

/// Место вне куска кода; что за номером — решает сборщик программы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Symbol {
    /// Начало функции программы (номер в списке функций сборки).
    Function(u32),
    /// Данные программы: тексты, постоянные таблицы (номер куска данных).
    Data(u32),
    /// Ячейка с адресом функции среды выполнения (номер в таблице внешних функций).
    External(u32),
}

/// Основа адреса в памяти.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryBase {
    Register(Register),
    /// Относительно счётчика команд (`[rip + метка]`).
    Label(Label),
    /// Относительно счётчика команд, место вне куска.
    Symbol(Symbol),
}

/// Адрес в памяти: `[база + номер × множитель + смещение]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Memory {
    pub base: MemoryBase,
    pub index: Option<(Register, Scale)>,
    pub displacement: i32,
}

impl Memory {
    /// `[база + смещение]`.
    pub fn at(base: Register, displacement: i32) -> Memory {
        Memory {
            base: MemoryBase::Register(base),
            index: None,
            displacement,
        }
    }

    /// `[база + номер × множитель + смещение]`. Номером не может быть `rsp`.
    pub fn indexed(base: Register, index: Register, scale: Scale, displacement: i32) -> Memory {
        assert_ne!(index, Register::Rsp, "rsp cannot be an index");
        Memory {
            base: MemoryBase::Register(base),
            index: Some((index, scale)),
            displacement,
        }
    }

    /// `[rip + метка]`.
    pub fn label(label: Label) -> Memory {
        Memory {
            base: MemoryBase::Label(label),
            index: None,
            displacement: 0,
        }
    }

    /// `[rip + символ + смещение]`.
    pub fn symbol(symbol: Symbol, displacement: i32) -> Memory {
        Memory {
            base: MemoryBase::Symbol(symbol),
            index: None,
            displacement,
        }
    }

    /// Тот же адрес дальше на `bytes` байт.
    pub fn offset(self, bytes: i32) -> Memory {
        Memory {
            displacement: self.displacement + bytes,
            ..self
        }
    }
}

/// Операнд, который может быть и регистром, и памятью (поле r/m команды).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Location {
    Register(Register),
    Memory(Memory),
}

impl From<Register> for Location {
    fn from(register: Register) -> Location {
        Location::Register(register)
    }
}

impl From<Memory> for Location {
    fn from(memory: Memory) -> Location {
        Location::Memory(memory)
    }
}

/// Операнд SIMD: регистр или память.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VectorLocation {
    Register(VectorRegister),
    Memory(Memory),
}

impl From<VectorRegister> for VectorLocation {
    fn from(register: VectorRegister) -> VectorLocation {
        VectorLocation::Register(register)
    }
}

impl From<Memory> for VectorLocation {
    fn from(memory: Memory) -> VectorLocation {
        VectorLocation::Memory(memory)
    }
}

/// Условие перехода, `setcc` и `cmov` (номер — как в кодировании).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Condition {
    Overflow = 0,
    NotOverflow = 1,
    /// Меньше без знака (перенос).
    Below = 2,
    AboveOrEqual = 3,
    Equal = 4,
    NotEqual = 5,
    BelowOrEqual = 6,
    Above = 7,
    Sign = 8,
    NotSign = 9,
    Parity = 10,
    NotParity = 11,
    /// Меньше со знаком.
    Less = 12,
    GreaterOrEqual = 13,
    LessOrEqual = 14,
    Greater = 15,
}

impl Condition {
    const ALL: [Condition; 16] = [
        Condition::Overflow,
        Condition::NotOverflow,
        Condition::Below,
        Condition::AboveOrEqual,
        Condition::Equal,
        Condition::NotEqual,
        Condition::BelowOrEqual,
        Condition::Above,
        Condition::Sign,
        Condition::NotSign,
        Condition::Parity,
        Condition::NotParity,
        Condition::Less,
        Condition::GreaterOrEqual,
        Condition::LessOrEqual,
        Condition::Greater,
    ];

    /// Противоположное условие (у пар условий номера отличаются младшим битом).
    pub fn opposite(self) -> Condition {
        Condition::ALL[(self as usize) ^ 1]
    }
}

/// Двухместные действия АЛУ (номер — поле `/r` в кодах 80/81/83).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArithmeticOperation {
    Add = 0,
    Or = 1,
    AddWithCarry = 2,
    SubtractWithBorrow = 3,
    And = 4,
    Subtract = 5,
    Xor = 6,
    Compare = 7,
}

/// Одноместные действия группы F6/F7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnaryOperation {
    Not = 2,
    Negate = 3,
    /// `rdx:rax = rax × операнд` без знака.
    MultiplyUnsigned = 4,
    /// `rdx:rax = rax × операнд` со знаком.
    MultiplySigned = 5,
    /// `rax = rdx:rax / операнд`, `rdx` — остаток; без знака.
    DivideUnsigned = 6,
    /// То же со знаком.
    DivideSigned = 7,
}

/// Сдвиги группы C1/D3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShiftOperation {
    RotateLeft = 0,
    RotateRight = 1,
    ShiftLeft = 4,
    ShiftRightLogical = 5,
    ShiftRightArithmetic = 7,
}

/// Действия над дробными числами (`vaddss`, `vmulps`...): код операции в карте 0F.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FloatOperation {
    SquareRoot = 0x51,
    And = 0x54,
    AndNot = 0x55,
    Or = 0x56,
    Xor = 0x57,
    Add = 0x58,
    Multiply = 0x59,
    Subtract = 0x5C,
    Minimum = 0x5D,
    Divide = 0x5E,
    Maximum = 0x5F,
}

/// Вид дробных данных команды: одно число или все места регистра, `float32` или `float64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FloatKind {
    /// `…ss`: одно `float32`.
    Single,
    /// `…sd`: одно `float64`.
    Double,
    /// `…ps`: четыре (или восемь) `float32`.
    PackedSingle,
    /// `…pd`: два (или четыре) `float64`.
    PackedDouble,
}

impl FloatKind {
    /// Поле `pp` префикса VEX: 0 — нет, 1 — 66, 2 — F3, 3 — F2.
    fn prefix_field(self) -> u8 {
        match self {
            FloatKind::PackedSingle => 0,
            FloatKind::PackedDouble => 1,
            FloatKind::Single => 2,
            FloatKind::Double => 3,
        }
    }
}

/// Способ округления `vroundss`/`vroundsd` (биты 0–1 непосредственного числа; бит 3 —
/// не сообщать о неточности).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Rounding {
    Nearest = 0,
    Down = 1,
    Up = 2,
    TowardZero = 3,
}

/// Карта кодов VEX.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpcodeMap {
    Map0F = 1,
    Map0F38 = 2,
    Map0F3A = 3,
}

/// Ссылка на место внутри куска, ждущая, когда место станет известно.
#[derive(Debug, Clone, Copy)]
struct Fixup {
    /// Где лежат 4 байта смещения.
    position: u32,
    /// Конец команды: смещение считается от него.
    end: u32,
    label: Label,
}

/// Ссылка на место вне куска: 4 байта по `position` должны стать `адрес(symbol) +
/// displacement − (начало куска + end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Relocation {
    pub position: u32,
    pub end: u32,
    pub symbol: Symbol,
    pub displacement: i32,
}

/// Готовый кусок кода: байты и ссылки на места вне его.
#[derive(Debug, Clone, Default)]
pub struct AssembledCode {
    pub bytes: Vec<u8>,
    pub relocations: Vec<Relocation>,
    /// Места, где лежат 8-байтные смещения от начала куска, к которым при загрузке надо
    /// прибавить адрес начала куска (адреса меток в данных: таблицы переходов).
    pub absolute_labels: Vec<u32>,
}

/// Собирает команды в байты.
#[derive(Debug, Default)]
pub struct Assembler {
    bytes: Vec<u8>,
    label_positions: Vec<Option<u32>>,
    fixups: Vec<Fixup>,
    relocations: Vec<Relocation>,
    /// `(место 8 байт, метка)`: абсолютный адрес метки.
    absolute_labels: Vec<(u32, Label)>,
    /// Регистры общего назначения, которые писали команды с прошлого `take_written` (бит —
    /// номер регистра). Вызов пишет все регистры, которые меняет вызов. Байты, собранные
    /// через `emit_bytes`, не учитываются.
    written: u16,
}

impl Assembler {
    pub fn new() -> Assembler {
        Assembler::default()
    }

    /// Какие регистры писали команды с прошлого вызова (бит — номер регистра); счёт
    /// начинается заново.
    pub fn take_written(&mut self) -> u16 {
        std::mem::take(&mut self.written)
    }

    fn wrote(&mut self, register: Register) {
        self.written |= 1 << register.number();
    }

    fn wrote_location(&mut self, location: Location) {
        if let Location::Register(register) = location {
            self.wrote(register);
        }
    }

    /// Вызов меняет все регистры, которые не сохраняет вызываемый (System V).
    fn wrote_call_clobbered(&mut self) {
        for register in [
            Register::Rax,
            Register::Rcx,
            Register::Rdx,
            Register::Rsi,
            Register::Rdi,
            Register::R8,
            Register::R9,
            Register::R10,
            Register::R11,
        ] {
            self.wrote(register);
        }
    }

    /// Сколько байтов уже собрано (смещение следующей команды).
    pub fn position(&self) -> u32 {
        u32::try_from(self.bytes.len()).expect("code is smaller than 4 GiB")
    }

    pub fn new_label(&mut self) -> Label {
        self.label_positions.push(None);
        Label(u32::try_from(self.label_positions.len() - 1).expect("too many labels"))
    }

    /// Метка указывает сюда.
    pub fn bind(&mut self, label: Label) {
        let slot = &mut self.label_positions[label.0 as usize];
        assert!(slot.is_none(), "a label is bound twice");
        *slot = Some(u32::try_from(self.bytes.len()).expect("code is smaller than 4 GiB"));
    }

    pub fn is_bound(&self, label: Label) -> bool {
        self.label_positions[label.0 as usize].is_some()
    }

    /// Разрешает метки. Ошибка — если на метку ссылаются, а она так и не поставлена.
    pub fn finish(mut self) -> Result<AssembledCode, String> {
        for fixup in &self.fixups {
            let target = self.label_positions[fixup.label.0 as usize]
                .ok_or_else(|| "a jump to a label that was never bound".to_string())?;
            let relative = i64::from(target) - i64::from(fixup.end);
            let relative = i32::try_from(relative).map_err(|_| "a jump is too far".to_string())?;
            let at = fixup.position as usize;
            self.bytes[at..at + 4].copy_from_slice(&relative.to_le_bytes());
        }
        let mut absolute_labels = Vec::new();
        for (position, label) in &self.absolute_labels {
            let target = self.label_positions[label.0 as usize]
                .ok_or_else(|| "an address of a label that was never bound".to_string())?;
            let at = *position as usize;
            self.bytes[at..at + 8].copy_from_slice(&u64::from(target).to_le_bytes());
            absolute_labels.push(*position);
        }
        Ok(AssembledCode {
            bytes: self.bytes,
            relocations: self.relocations,
            absolute_labels,
        })
    }

    // ----- Данные -----

    pub fn emit_bytes(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// Дополняет до кратного `alignment` байтами `filler` (`int3` в коде, нули в данных).
    pub fn align(&mut self, alignment: u32, filler: u8) {
        while !self.position().is_multiple_of(alignment) {
            self.bytes.push(filler);
        }
    }

    /// 8 байт — абсолютный адрес метки (заполнит загрузчик).
    pub fn emit_label_address(&mut self, label: Label) {
        self.absolute_labels.push((self.position(), label));
        self.bytes.extend_from_slice(&[0; 8]);
    }

    // ----- Общее кодирование -----

    /// Кодирует команду с полем ModRM.
    ///
    /// - `operand_size_prefix` — префикс 66 (16-битные данные);
    /// - `mandatory_prefix` — обязательный префикс команды (F3 у `popcnt`), стоит до REX;
    /// - `wide` — бит REX.W (64-битные данные);
    /// - `byte_registers` — команда работает с байтовыми регистрами: тогда у `spl`, `bpl`,
    ///   `sil`, `dil` обязателен REX (без него эти номера значат `ah`–`bh`): у r/m или у
    ///   обоих операндов;
    /// - `reg` — поле reg (номер регистра или расширение кода `/n`);
    /// - `immediate` — байты непосредственного числа после адреса.
    #[allow(clippy::too_many_arguments)]
    fn encode(
        &mut self,
        operand_size_prefix: bool,
        mandatory_prefix: Option<u8>,
        wide: bool,
        byte_registers: ByteRegisters,
        opcode: &[u8],
        reg: u8,
        rm: Location,
        immediate: &[u8],
    ) {
        if operand_size_prefix {
            self.bytes.push(0x66);
        }
        if let Some(prefix) = mandatory_prefix {
            self.bytes.push(prefix);
        }
        let (index_extended, base_extended, rm_register) = match rm {
            Location::Register(register) => (false, register.is_extended(), Some(register)),
            Location::Memory(memory) => {
                let index = memory.index.is_some_and(|(index, _)| index.is_extended());
                let base = matches!(memory.base, MemoryBase::Register(base) if base.is_extended());
                (index, base, None)
            }
        };
        // Поле reg — регистр, только если это не расширение кода (`/n`): у команд с
        // расширением (`/0`–`/7`) номер не значит `spl`–`dil`.
        let is_byte_register = |number: u8| (4..8).contains(&number);
        let needs_byte_rex = match byte_registers {
            ByteRegisters::No => false,
            ByteRegisters::Operand => {
                rm_register.is_some_and(|register| is_byte_register(register.number()))
            }
            ByteRegisters::Both => {
                is_byte_register(reg)
                    || rm_register.is_some_and(|register| is_byte_register(register.number()))
            }
        };
        let rex = 0x40
            | (u8::from(wide) << 3)
            | (u8::from(reg >= 8) << 2)
            | (u8::from(index_extended) << 1)
            | u8::from(base_extended);
        if rex != 0x40 || needs_byte_rex {
            self.bytes.push(rex);
        }
        self.bytes.extend_from_slice(opcode);
        self.encode_operand(reg & 7, rm, immediate.len());
        self.bytes.extend_from_slice(immediate);
    }

    /// ModRM, SIB и смещение адреса. `trailing` — сколько байтов команды идёт после них
    /// (непосредственное число): адрес относительно `rip` считается от конца команды.
    fn encode_operand(&mut self, reg: u8, rm: Location, trailing: usize) {
        let memory = match rm {
            Location::Register(register) => {
                self.bytes.push(0xC0 | (reg << 3) | register.low_bits());
                return;
            }
            Location::Memory(memory) => memory,
        };
        let trailing = u32::try_from(trailing).expect("a short immediate");
        match memory.base {
            MemoryBase::Label(label) => {
                assert!(
                    memory.index.is_none(),
                    "rip-relative addresses have no index"
                );
                self.bytes.push((reg << 3) | 5);
                let position = self.position();
                self.fixups.push(Fixup {
                    position,
                    end: position + 4 + trailing,
                    label,
                });
                self.bytes
                    .extend_from_slice(&memory.displacement.to_le_bytes());
                assert_eq!(
                    memory.displacement, 0,
                    "a label address has no displacement"
                );
            }
            MemoryBase::Symbol(symbol) => {
                assert!(
                    memory.index.is_none(),
                    "rip-relative addresses have no index"
                );
                self.bytes.push((reg << 3) | 5);
                let position = self.position();
                self.relocations.push(Relocation {
                    position,
                    end: position + 4 + trailing,
                    symbol,
                    displacement: memory.displacement,
                });
                self.bytes.extend_from_slice(&[0; 4]);
            }
            MemoryBase::Register(base) => {
                let displacement = memory.displacement;
                // `rbp` и `r13` без смещения кодируются только с нулевым байтом смещения.
                let mode = if displacement == 0 && base.low_bits() != 5 {
                    0
                } else if i8::try_from(displacement).is_ok() {
                    1
                } else {
                    2
                };
                // `rsp` и `r12` как основа требуют байта SIB.
                if memory.index.is_some() || base.low_bits() == 4 {
                    self.bytes.push((mode << 6) | (reg << 3) | 4);
                    let (index, scale) = match memory.index {
                        Some((index, scale)) => (index.low_bits(), scale as u8),
                        None => (4, 0),
                    };
                    self.bytes
                        .push((scale << 6) | (index << 3) | base.low_bits());
                } else {
                    self.bytes.push((mode << 6) | (reg << 3) | base.low_bits());
                }
                match mode {
                    1 => self.bytes.push(displacement as u8),
                    2 => self.bytes.extend_from_slice(&displacement.to_le_bytes()),
                    _ => {}
                }
            }
        }
    }

    /// Команда с обычной шириной: 66 у `Word`, REX.W у `Quad`; у `Byte` — код `byte_opcode`.
    /// `reg` — регистр (`Reg::Register`) или расширение кода (`Reg::Extension`).
    fn encode_sized(
        &mut self,
        width: Width,
        byte_opcode: &[u8],
        opcode: &[u8],
        reg: Reg,
        rm: Location,
        immediate: &[u8],
    ) {
        let (reg, byte_registers) = match (reg, width) {
            (_, Width::Word | Width::Double | Width::Quad) => (reg.number(), ByteRegisters::No),
            (Reg::Register(register), Width::Byte) => (register.number(), ByteRegisters::Both),
            (Reg::Extension(extension), Width::Byte) => (extension, ByteRegisters::Operand),
        };
        let opcode = if width == Width::Byte {
            byte_opcode
        } else {
            opcode
        };
        self.encode(
            width == Width::Word,
            None,
            width == Width::Quad,
            byte_registers,
            opcode,
            reg,
            rm,
            immediate,
        );
    }

    /// Команда VEX: `vvvv` — второй источник (или 0), `long` — 256 бит (L=1).
    #[allow(clippy::too_many_arguments)]
    fn encode_vex(
        &mut self,
        map: OpcodeMap,
        prefix_field: u8,
        wide: bool,
        long: bool,
        opcode: u8,
        reg: u8,
        source: u8,
        rm: VectorOrGeneral,
        immediate: &[u8],
    ) {
        let (rm_location, index_extended, base_extended) = match rm {
            VectorOrGeneral::Vector(register) => (
                Location::Register(general_alias(register.0 & 7)),
                false,
                register.0 >= 8,
            ),
            VectorOrGeneral::General(register) => {
                (Location::Register(register), false, register.is_extended())
            }
            VectorOrGeneral::Memory(memory) => {
                let index = memory.index.is_some_and(|(index, _)| index.is_extended());
                let base = matches!(memory.base, MemoryBase::Register(base) if base.is_extended());
                (Location::Memory(memory), index, base)
            }
        };
        let r = u8::from(reg < 8) << 7;
        let x = u8::from(!index_extended) << 6;
        let b = u8::from(!base_extended) << 5;
        let vvvv = (!source & 0xF) << 3;
        let length = u8::from(long) << 2;
        if map == OpcodeMap::Map0F && !wide && !index_extended && !base_extended {
            // Двухбайтный VEX (C5).
            self.bytes.push(0xC5);
            self.bytes.push(r | vvvv | length | prefix_field);
        } else {
            self.bytes.push(0xC4);
            self.bytes.push(r | x | b | map as u8);
            self.bytes
                .push((u8::from(wide) << 7) | vvvv | length | prefix_field);
        }
        self.bytes.push(opcode);
        self.encode_operand(reg & 7, rm_location, immediate.len());
        self.bytes.extend_from_slice(immediate);
    }

    // ----- Пересылки -----

    /// `mov` регистр ← регистр.
    pub fn move_register(&mut self, width: Width, destination: Register, source: Register) {
        self.wrote(destination);
        self.encode_sized(
            width,
            &[0x88],
            &[0x89],
            Reg::Register(source),
            destination.into(),
            &[],
        );
    }

    /// Число в регистр (весь регистр, 64 бита) самой короткой командой.
    pub fn move_immediate(&mut self, destination: Register, value: i64) {
        self.wrote(destination);
        if let Ok(value) = u32::try_from(value) {
            // `mov r32, imm32` обнуляет старшую половину.
            if destination.is_extended() {
                self.bytes.push(0x41);
            }
            self.bytes.push(0xB8 + destination.low_bits());
            self.bytes.extend_from_slice(&value.to_le_bytes());
        } else if let Ok(value) = i32::try_from(value) {
            self.encode(
                false,
                None,
                true,
                ByteRegisters::No,
                &[0xC7],
                0,
                destination.into(),
                &value.to_le_bytes(),
            );
        } else {
            self.bytes.push(0x48 | u8::from(destination.is_extended()));
            self.bytes.push(0xB8 + destination.low_bits());
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
    }

    /// `mov` регистр ← память.
    pub fn load(&mut self, width: Width, destination: Register, source: Memory) {
        self.wrote(destination);
        self.encode_sized(
            width,
            &[0x8A],
            &[0x8B],
            Reg::Register(destination),
            source.into(),
            &[],
        );
    }

    /// `mov` память ← регистр.
    pub fn store(&mut self, width: Width, destination: Memory, source: Register) {
        self.encode_sized(
            width,
            &[0x88],
            &[0x89],
            Reg::Register(source),
            destination.into(),
            &[],
        );
    }

    /// `mov` память ← число (у `Quad` число расширяется знаком из 32 бит).
    pub fn store_immediate(&mut self, width: Width, destination: Memory, value: i32) {
        let immediate = value.to_le_bytes();
        let immediate: &[u8] = match width {
            Width::Byte => &immediate[..1],
            Width::Word => &immediate[..2],
            _ => &immediate,
        };
        self.encode_sized(
            width,
            &[0xC6],
            &[0xC7],
            Reg::Extension(0),
            destination.into(),
            immediate,
        );
    }

    /// `movzx`/`mov r32`: младшие `from` байтов источника, дополненные нулями до 64 бит.
    pub fn zero_extend(&mut self, from: Width, destination: Register, source: impl Into<Location>) {
        self.wrote(destination);
        let source = source.into();
        match from {
            Width::Byte | Width::Word => {
                let opcode = if from == Width::Byte { 0xB6 } else { 0xB7 };
                self.encode(
                    false,
                    None,
                    false,
                    if from == Width::Byte {
                        ByteRegisters::Operand
                    } else {
                        ByteRegisters::No
                    },
                    &[0x0F, opcode],
                    destination.number(),
                    source,
                    &[],
                );
            }
            Width::Double => self.encode(
                false,
                None,
                false,
                ByteRegisters::No,
                &[0x8B],
                destination.number(),
                source,
                &[],
            ),
            Width::Quad => self.encode(
                false,
                None,
                true,
                ByteRegisters::No,
                &[0x8B],
                destination.number(),
                source,
                &[],
            ),
        }
    }

    /// `movsx`/`movsxd`: младшие `from` байтов источника, расширенные знаком до 64 бит.
    pub fn sign_extend(&mut self, from: Width, destination: Register, source: impl Into<Location>) {
        self.wrote(destination);
        let source = source.into();
        let opcode: &[u8] = match from {
            Width::Byte => &[0x0F, 0xBE],
            Width::Word => &[0x0F, 0xBF],
            Width::Double => &[0x63],
            Width::Quad => &[0x8B],
        };
        self.encode(
            false,
            None,
            true,
            if from == Width::Byte {
                ByteRegisters::Operand
            } else {
                ByteRegisters::No
            },
            opcode,
            destination.number(),
            source,
            &[],
        );
    }

    /// `lea`: адрес в регистр.
    pub fn load_address(&mut self, destination: Register, source: Memory) {
        self.wrote(destination);
        self.encode(
            false,
            None,
            true,
            ByteRegisters::No,
            &[0x8D],
            destination.number(),
            source.into(),
            &[],
        );
    }

    /// `cmov` при условии.
    pub fn conditional_move(
        &mut self,
        condition: Condition,
        width: Width,
        destination: Register,
        source: impl Into<Location>,
    ) {
        assert_ne!(width, Width::Byte, "cmov has no byte form");
        self.wrote(destination);
        self.encode_sized(
            width,
            &[],
            &[0x0F, 0x40 + condition as u8],
            Reg::Register(destination),
            source.into(),
            &[],
        );
    }

    // ----- Арифметика -----

    /// `op место, регистр` (`add`, `sub`, `cmp`...).
    pub fn arithmetic(
        &mut self,
        operation: ArithmeticOperation,
        width: Width,
        destination: impl Into<Location>,
        source: Register,
    ) {
        let destination = destination.into();
        if operation != ArithmeticOperation::Compare {
            self.wrote_location(destination);
        }
        let base = (operation as u8) << 3;
        self.encode_sized(
            width,
            &[base],
            &[base + 1],
            Reg::Register(source),
            destination,
            &[],
        );
    }

    /// `op регистр, место`.
    pub fn arithmetic_from(
        &mut self,
        operation: ArithmeticOperation,
        width: Width,
        destination: Register,
        source: Memory,
    ) {
        if operation != ArithmeticOperation::Compare {
            self.wrote(destination);
        }
        let base = (operation as u8) << 3;
        self.encode_sized(
            width,
            &[base + 2],
            &[base + 3],
            Reg::Register(destination),
            source.into(),
            &[],
        );
    }

    /// `op место, число` (у `Quad` число расширяется знаком из 32 бит).
    pub fn arithmetic_immediate(
        &mut self,
        operation: ArithmeticOperation,
        width: Width,
        destination: impl Into<Location>,
        value: i32,
    ) {
        let destination = destination.into();
        if operation != ArithmeticOperation::Compare {
            self.wrote_location(destination);
        }
        let reg = operation as u8;
        if width == Width::Byte {
            self.encode_sized(
                width,
                &[0x80],
                &[],
                Reg::Extension(reg),
                destination,
                &[value as u8],
            );
        } else if let Ok(short) = i8::try_from(value) {
            self.encode_sized(
                width,
                &[],
                &[0x83],
                Reg::Extension(reg),
                destination,
                &[short as u8],
            );
        } else if width == Width::Word {
            let bytes = value.to_le_bytes();
            self.encode_sized(
                width,
                &[],
                &[0x81],
                Reg::Extension(reg),
                destination,
                &bytes[..2],
            );
        } else {
            self.encode_sized(
                width,
                &[],
                &[0x81],
                Reg::Extension(reg),
                destination,
                &value.to_le_bytes(),
            );
        }
    }

    /// `test место, регистр` (флаги по `и`, без записи).
    pub fn test(&mut self, width: Width, left: impl Into<Location>, right: Register) {
        self.encode_sized(
            width,
            &[0x84],
            &[0x85],
            Reg::Register(right),
            left.into(),
            &[],
        );
    }

    /// `imul регистр, место` — младшая половина произведения; OF — если не поместилось.
    pub fn multiply(&mut self, width: Width, destination: Register, source: impl Into<Location>) {
        assert_ne!(width, Width::Byte, "imul r, r/m has no byte form");
        self.wrote(destination);
        self.encode_sized(
            width,
            &[],
            &[0x0F, 0xAF],
            Reg::Register(destination),
            source.into(),
            &[],
        );
    }

    /// `imul регистр, место, число` — младшая половина произведения на 32-битное число;
    /// OF — если не поместилось.
    pub fn multiply_immediate(
        &mut self,
        width: Width,
        destination: Register,
        source: impl Into<Location>,
        value: i32,
    ) {
        assert_ne!(width, Width::Byte, "imul r, r/m, imm has no byte form");
        self.wrote(destination);
        // Число в байт — короткая форма `6B` (как у ассемблера GNU).
        let (opcode, immediate) = match (i8::try_from(value), width) {
            (Ok(short), _) => (0x6B, vec![short as u8]),
            (Err(_), Width::Word) => (0x69, (value as i16).to_le_bytes().to_vec()),
            (Err(_), _) => (0x69, value.to_le_bytes().to_vec()),
        };
        self.encode_sized(
            width,
            &[],
            &[opcode],
            Reg::Register(destination),
            source.into(),
            &immediate,
        );
    }

    /// Группа F6/F7: `not`, `neg`, `mul`, `imul`, `div`, `idiv` с одним операндом.
    pub fn unary(&mut self, operation: UnaryOperation, width: Width, operand: impl Into<Location>) {
        let operand = operand.into();
        match operation {
            UnaryOperation::Not | UnaryOperation::Negate => self.wrote_location(operand),
            _ => {
                self.wrote(Register::Rax);
                self.wrote(Register::Rdx);
            }
        }
        self.encode_sized(
            width,
            &[0xF6],
            &[0xF7],
            Reg::Extension(operation as u8),
            operand,
            &[],
        );
    }

    /// `cwd`/`cdq`/`cqo`: знак `rax` во весь `rdx` (перед `idiv`).
    pub fn sign_extend_accumulator(&mut self, width: Width) {
        self.wrote(Register::Rdx);
        match width {
            Width::Byte => panic!("cbw is not needed: 8-bit division uses ax"),
            Width::Word => self.bytes.extend_from_slice(&[0x66, 0x99]),
            Width::Double => self.bytes.push(0x99),
            Width::Quad => self.bytes.extend_from_slice(&[0x48, 0x99]),
        }
    }

    /// Сдвиг на `cl`.
    pub fn shift(
        &mut self,
        operation: ShiftOperation,
        width: Width,
        destination: impl Into<Location>,
    ) {
        let destination = destination.into();
        self.wrote_location(destination);
        self.encode_sized(
            width,
            &[0xD2],
            &[0xD3],
            Reg::Extension(operation as u8),
            destination,
            &[],
        );
    }

    /// Сдвиг на число.
    pub fn shift_immediate(
        &mut self,
        operation: ShiftOperation,
        width: Width,
        destination: impl Into<Location>,
        amount: u8,
    ) {
        let destination = destination.into();
        self.wrote_location(destination);
        self.encode_sized(
            width,
            &[0xC0],
            &[0xC1],
            Reg::Extension(operation as u8),
            destination,
            &[amount],
        );
    }

    /// `setcc`: байт 0 или 1.
    pub fn set_condition(&mut self, condition: Condition, destination: impl Into<Location>) {
        let destination = destination.into();
        self.wrote_location(destination);
        self.encode(
            false,
            None,
            false,
            ByteRegisters::Operand,
            &[0x0F, 0x90 + condition as u8],
            0,
            destination,
            &[],
        );
    }

    /// `mov r32, 0` и `setcc r8`: весь регистр — 0 или 1. `mov` флагов не трогает и рвёт
    /// зависимость: `setcc` пишет только младший байт и иначе ждал бы прежнего значения
    /// регистра (у процессоров Intel запись байта сливается с остальным регистром).
    pub fn set_condition_to_register(&mut self, condition: Condition, destination: Register) {
        self.move_immediate(destination, 0);
        self.set_condition(condition, destination);
    }

    /// `popcnt` (число единичных битов).
    pub fn count_ones(&mut self, width: Width, destination: Register, source: impl Into<Location>) {
        self.bit_count(0xB8, width, destination, source.into());
    }

    /// `lzcnt` (нулей перед старшей единицей; у нуля — ширина).
    pub fn count_leading_zeros(
        &mut self,
        width: Width,
        destination: Register,
        source: impl Into<Location>,
    ) {
        self.bit_count(0xBD, width, destination, source.into());
    }

    /// `tzcnt` (нулей после младшей единицы; у нуля — ширина).
    pub fn count_trailing_zeros(
        &mut self,
        width: Width,
        destination: Register,
        source: impl Into<Location>,
    ) {
        self.bit_count(0xBC, width, destination, source.into());
    }

    fn bit_count(&mut self, opcode: u8, width: Width, destination: Register, source: Location) {
        assert_ne!(width, Width::Byte, "bit counting has no byte form");
        self.wrote(destination);
        self.encode(
            width == Width::Word,
            Some(0xF3),
            width == Width::Quad,
            ByteRegisters::No,
            &[0x0F, opcode],
            destination.number(),
            source,
            &[],
        );
    }

    // ----- Переходы и вызовы -----

    /// `jmp метка`. Назад — коротким переходом, если достаёт.
    pub fn jump(&mut self, target: Label) {
        if let Some(short) = self.short_distance(target, 2) {
            self.bytes.extend_from_slice(&[0xEB, short as u8]);
            return;
        }
        self.bytes.push(0xE9);
        self.push_label_offset(target);
    }

    /// `jcc метка`.
    pub fn jump_if(&mut self, condition: Condition, target: Label) {
        if let Some(short) = self.short_distance(target, 2) {
            self.bytes
                .extend_from_slice(&[0x70 + condition as u8, short as u8]);
            return;
        }
        self.bytes
            .extend_from_slice(&[0x0F, 0x80 + condition as u8]);
        self.push_label_offset(target);
    }

    /// Смещение короткого перехода назад к уже поставленной метке, если оно в байт.
    fn short_distance(&self, target: Label, length: u32) -> Option<i8> {
        let target = self.label_positions[target.0 as usize]?;
        let relative = i64::from(target) - i64::from(self.position() + length);
        i8::try_from(relative).ok()
    }

    fn push_label_offset(&mut self, target: Label) {
        let position = self.position();
        self.fixups.push(Fixup {
            position,
            end: position + 4,
            label: target,
        });
        self.bytes.extend_from_slice(&[0; 4]);
    }

    /// `call символ` (функция программы).
    pub fn call(&mut self, target: Symbol) {
        self.wrote_call_clobbered();
        self.bytes.push(0xE8);
        let position = self.position();
        self.relocations.push(Relocation {
            position,
            end: position + 4,
            symbol: target,
            displacement: 0,
        });
        self.bytes.extend_from_slice(&[0; 4]);
    }

    /// `jmp символ`.
    pub fn jump_to_symbol(&mut self, target: Symbol) {
        self.wrote_call_clobbered();
        self.bytes.push(0xE9);
        let position = self.position();
        self.relocations.push(Relocation {
            position,
            end: position + 4,
            symbol: target,
            displacement: 0,
        });
        self.bytes.extend_from_slice(&[0; 4]);
    }

    /// `call место` — по адресу в регистре или в памяти.
    pub fn call_indirect(&mut self, target: impl Into<Location>) {
        self.wrote_call_clobbered();
        self.encode(
            false,
            None,
            false,
            ByteRegisters::No,
            &[0xFF],
            2,
            target.into(),
            &[],
        );
    }

    /// `jmp место` — по адресу в регистре или в памяти.
    pub fn jump_indirect(&mut self, target: impl Into<Location>) {
        self.encode(
            false,
            None,
            false,
            ByteRegisters::No,
            &[0xFF],
            4,
            target.into(),
            &[],
        );
    }

    pub fn return_from_function(&mut self) {
        self.bytes.push(0xC3);
    }

    pub fn push(&mut self, register: Register) {
        if register.is_extended() {
            self.bytes.push(0x41);
        }
        self.bytes.push(0x50 + register.low_bits());
    }

    pub fn pop(&mut self, register: Register) {
        self.wrote(register);
        if register.is_extended() {
            self.bytes.push(0x41);
        }
        self.bytes.push(0x58 + register.low_bits());
    }

    /// Порядок байтов наоборот: `bswap` (32 и 64 бита) или `rol r16, 8` (16 бит).
    pub fn byte_swap(&mut self, width: Width, register: Register) {
        self.wrote(register);
        match width {
            Width::Byte => {}
            Width::Word => {
                self.shift_immediate(ShiftOperation::RotateLeft, Width::Word, register, 8)
            }
            Width::Double | Width::Quad => {
                let rex =
                    0x40 | (u8::from(width == Width::Quad) << 3) | u8::from(register.is_extended());
                if rex != 0x40 {
                    self.bytes.push(rex);
                }
                self.bytes
                    .extend_from_slice(&[0x0F, 0xC8 + register.low_bits()]);
            }
        }
    }

    /// `push qword ptr [место]`.
    pub fn push_memory(&mut self, source: Memory) {
        self.encode(
            false,
            None,
            false,
            ByteRegisters::No,
            &[0xFF],
            6,
            source.into(),
            &[],
        );
    }

    /// `pop qword ptr [место]`.
    pub fn pop_memory(&mut self, destination: Memory) {
        self.encode(
            false,
            None,
            false,
            ByteRegisters::No,
            &[0x8F],
            0,
            destination.into(),
            &[],
        );
    }

    /// `ud2`: недопустимая команда — сюда выполнение не доходит.
    pub fn undefined_instruction(&mut self) {
        self.bytes.extend_from_slice(&[0x0F, 0x0B]);
    }

    /// `rep movsb`: копирует `rcx` байтов из `[rsi]` в `[rdi]`.
    pub fn repeat_move_bytes(&mut self) {
        self.wrote(Register::Rsi);
        self.wrote(Register::Rdi);
        self.wrote(Register::Rcx);
        self.bytes.extend_from_slice(&[0xF3, 0xA4]);
    }

    /// `rep stosb`: пишет `al` в `rcx` байтов по `[rdi]`.
    pub fn repeat_store_bytes(&mut self) {
        self.wrote(Register::Rdi);
        self.wrote(Register::Rcx);
        self.bytes.extend_from_slice(&[0xF3, 0xAA]);
    }

    /// `mfence`.
    pub fn memory_fence(&mut self) {
        self.bytes.extend_from_slice(&[0x0F, 0xAE, 0xF0]);
    }

    /// `pause` (подсказка процессору в цикле ожидания).
    pub fn pause(&mut self) {
        self.bytes.extend_from_slice(&[0xF3, 0x90]);
    }

    /// `rdtsc`: счётчик тактов в `edx:eax`.
    pub fn read_timestamp_counter(&mut self) {
        self.wrote(Register::Rax);
        self.wrote(Register::Rdx);
        self.bytes.extend_from_slice(&[0x0F, 0x31]);
    }

    /// `lock xadd место, регистр`: прибавляет и возвращает прежнее значение.
    pub fn atomic_exchange_add(&mut self, width: Width, destination: Memory, source: Register) {
        self.wrote(source);
        self.bytes.push(0xF0);
        self.encode_sized(
            width,
            &[0x0F, 0xC0],
            &[0x0F, 0xC1],
            Reg::Register(source),
            destination.into(),
            &[],
        );
    }

    /// `lock cmpxchg место, регистр`: если `[место] == rax` — пишет регистр, иначе читает
    /// `[место]` в `rax`. ZF — удалось ли.
    pub fn atomic_compare_exchange(&mut self, width: Width, destination: Memory, source: Register) {
        self.wrote(Register::Rax);
        self.bytes.push(0xF0);
        self.encode_sized(
            width,
            &[0x0F, 0xB0],
            &[0x0F, 0xB1],
            Reg::Register(source),
            destination.into(),
            &[],
        );
    }

    /// `xchg место, регистр` (с памятью — всегда атомарно).
    pub fn exchange(&mut self, width: Width, destination: Memory, source: Register) {
        self.wrote(source);
        self.encode_sized(
            width,
            &[0x86],
            &[0x87],
            Reg::Register(source),
            destination.into(),
            &[],
        );
    }

    // ----- Дробные числа и SIMD (AVX, кодирование VEX) -----

    /// `vmovss`/`vmovsd`/`vmovups`/`vmovupd` регистр ← память (у `Single`/`Double`
    /// остальные места обнуляются).
    pub fn load_float(&mut self, kind: FloatKind, destination: VectorRegister, source: Memory) {
        self.encode_vex(
            OpcodeMap::Map0F,
            kind.prefix_field(),
            false,
            false,
            0x10,
            destination.0,
            0,
            VectorOrGeneral::Memory(source),
            &[],
        );
    }

    /// `vmovss`/`vmovsd`/`vmovups`/`vmovupd` память ← регистр.
    pub fn store_float(&mut self, kind: FloatKind, destination: Memory, source: VectorRegister) {
        self.encode_vex(
            OpcodeMap::Map0F,
            kind.prefix_field(),
            false,
            false,
            0x11,
            source.0,
            0,
            VectorOrGeneral::Memory(destination),
            &[],
        );
    }

    /// `vmovaps` регистр ← регистр (все 128 бит).
    pub fn move_vector(&mut self, destination: VectorRegister, source: VectorRegister) {
        self.encode_vex(
            OpcodeMap::Map0F,
            0,
            false,
            false,
            0x28,
            destination.0,
            0,
            VectorOrGeneral::Vector(source),
            &[],
        );
    }

    /// `vmovdqu` 128 бит регистр ← память.
    pub fn load_vector(&mut self, destination: VectorRegister, source: Memory) {
        self.encode_vex(
            OpcodeMap::Map0F,
            2,
            false,
            false,
            0x6F,
            destination.0,
            0,
            VectorOrGeneral::Memory(source),
            &[],
        );
    }

    /// `vmovdqu` 128 бит память ← регистр.
    pub fn store_vector(&mut self, destination: Memory, source: VectorRegister) {
        self.encode_vex(
            OpcodeMap::Map0F,
            2,
            false,
            false,
            0x7F,
            source.0,
            0,
            VectorOrGeneral::Memory(destination),
            &[],
        );
    }

    /// `vmovdqu` 256 бит (весь `ymm`) регистр ← память.
    pub fn load_wide_vector(&mut self, destination: VectorRegister, source: Memory) {
        self.encode_vex(
            OpcodeMap::Map0F,
            2,
            false,
            true,
            0x6F,
            destination.0,
            0,
            VectorOrGeneral::Memory(source),
            &[],
        );
    }

    /// `vmovdqu` 256 бит память ← регистр (весь `ymm`).
    pub fn store_wide_vector(&mut self, destination: Memory, source: VectorRegister) {
        self.encode_vex(
            OpcodeMap::Map0F,
            2,
            false,
            true,
            0x7F,
            source.0,
            0,
            VectorOrGeneral::Memory(destination),
            &[],
        );
    }

    /// `cld`: строковые команды идут вперёд (так требует соглашение о вызовах).
    pub fn clear_direction(&mut self) {
        self.bytes.push(0xFC);
    }

    /// `iretq`: возврат из прерывания (rip, cs, rflags, rsp, ss со стека).
    pub fn interrupt_return(&mut self) {
        self.bytes.extend_from_slice(&[0x48, 0xCF]);
    }

    /// `vmovd`/`vmovq` регистр SIMD ← регистр общего назначения (младшие 32 или 64 бита,
    /// остальное — нули).
    pub fn move_to_vector(&mut self, width: Width, destination: VectorRegister, source: Register) {
        self.encode_vex(
            OpcodeMap::Map0F,
            1,
            width == Width::Quad,
            false,
            0x6E,
            destination.0,
            0,
            VectorOrGeneral::General(source),
            &[],
        );
    }

    /// `vmovd`/`vmovq` регистр общего назначения ← младшие 32 или 64 бита регистра SIMD.
    pub fn move_from_vector(
        &mut self,
        width: Width,
        destination: Register,
        source: VectorRegister,
    ) {
        self.wrote(destination);
        self.encode_vex(
            OpcodeMap::Map0F,
            1,
            width == Width::Quad,
            false,
            0x7E,
            source.0,
            0,
            VectorOrGeneral::General(destination),
            &[],
        );
    }

    /// `vaddss x, a, b` и родня: `destination = left op right` (у одного числа старшие
    /// места берутся из `left`).
    pub fn float_operation(
        &mut self,
        operation: FloatOperation,
        kind: FloatKind,
        destination: VectorRegister,
        left: VectorRegister,
        right: impl Into<VectorLocation>,
    ) {
        let right = match right.into() {
            VectorLocation::Register(register) => VectorOrGeneral::Vector(register),
            VectorLocation::Memory(memory) => VectorOrGeneral::Memory(memory),
        };
        self.encode_vex(
            OpcodeMap::Map0F,
            kind.prefix_field(),
            false,
            false,
            operation as u8,
            destination.0,
            left.0,
            right,
            &[],
        );
    }

    /// `vucomiss`/`vucomisd`: сравнение двух чисел во флаги (ZF, PF, CF; PF — «не число»).
    pub fn compare_floats(
        &mut self,
        kind: FloatKind,
        left: VectorRegister,
        right: impl Into<VectorLocation>,
    ) {
        let prefix = if kind == FloatKind::Double { 1 } else { 0 };
        let right = match right.into() {
            VectorLocation::Register(register) => VectorOrGeneral::Vector(register),
            VectorLocation::Memory(memory) => VectorOrGeneral::Memory(memory),
        };
        self.encode_vex(
            OpcodeMap::Map0F,
            prefix,
            false,
            false,
            0x2E,
            left.0,
            0,
            right,
            &[],
        );
    }

    /// `vcvtsi2ss`/`vcvtsi2sd`: целое со знаком (32 или 64 бита) → дробное.
    pub fn integer_to_float(
        &mut self,
        kind: FloatKind,
        width: Width,
        destination: VectorRegister,
        source: Register,
    ) {
        self.encode_vex(
            OpcodeMap::Map0F,
            kind.prefix_field(),
            width == Width::Quad,
            false,
            0x2A,
            destination.0,
            destination.0,
            VectorOrGeneral::General(source),
            &[],
        );
    }

    /// `vcvttss2si`/`vcvttsd2si`: дробное → целое со знаком, отбрасывая дробную часть.
    pub fn float_to_integer(
        &mut self,
        kind: FloatKind,
        width: Width,
        destination: Register,
        source: VectorRegister,
    ) {
        self.wrote(destination);
        self.encode_vex(
            OpcodeMap::Map0F,
            kind.prefix_field(),
            width == Width::Quad,
            false,
            0x2C,
            destination.number(),
            0,
            VectorOrGeneral::Vector(source),
            &[],
        );
    }

    /// `vcvtss2sd` (`from` — `Single`) или `vcvtsd2ss` (`from` — `Double`). Старшие места —
    /// из `source`, не из `destination`: иначе команда ждала бы прежнего значения
    /// `destination` (ложная зависимость).
    pub fn convert_float(
        &mut self,
        from: FloatKind,
        destination: VectorRegister,
        source: VectorRegister,
    ) {
        self.encode_vex(
            OpcodeMap::Map0F,
            from.prefix_field(),
            false,
            false,
            0x5A,
            destination.0,
            source.0,
            VectorOrGeneral::Vector(source),
            &[],
        );
    }

    /// `vroundss`/`vroundsd` с отключённым сообщением о неточности; старшие места — из
    /// `source` (без ложной зависимости от `destination`).
    pub fn round_float(
        &mut self,
        kind: FloatKind,
        rounding: Rounding,
        destination: VectorRegister,
        source: VectorRegister,
    ) {
        let opcode = if kind == FloatKind::Double {
            0x0B
        } else {
            0x0A
        };
        self.encode_vex(
            OpcodeMap::Map0F3A,
            1,
            false,
            false,
            opcode,
            destination.0,
            source.0,
            VectorOrGeneral::Vector(source),
            &[rounding as u8 | 8],
        );
    }

    /// `vfmadd231ss`/`vfmadd231sd`: `destination += left × right` одним округлением.
    pub fn fused_multiply_add(
        &mut self,
        kind: FloatKind,
        destination: VectorRegister,
        left: VectorRegister,
        right: VectorRegister,
    ) {
        self.encode_vex(
            OpcodeMap::Map0F38,
            1,
            kind == FloatKind::Double,
            false,
            0xB9,
            destination.0,
            left.0,
            VectorOrGeneral::Vector(right),
            &[],
        );
    }

    /// `vinsertps`: `destination` — копия `source`, у которой место `to` заменено местом
    /// `from` регистра `lane_source`, а места с битами `zeroed` (биты 0–3) — нули.
    pub fn insert_float_lane(
        &mut self,
        destination: VectorRegister,
        source: VectorRegister,
        lane_source: VectorRegister,
        from: u8,
        to: u8,
        zeroed: u8,
    ) {
        self.encode_vex(
            OpcodeMap::Map0F3A,
            1,
            false,
            false,
            0x21,
            destination.0,
            source.0,
            VectorOrGeneral::Vector(lane_source),
            &[(from & 3) << 6 | (to & 3) << 4 | (zeroed & 15)],
        );
    }

    /// `vinsertps` с числом из памяти: `destination` — копия `source`, у которой место
    /// `to` — 4 байта по адресу `source_memory`, а места с битами `zeroed` — нули.
    pub fn insert_float_lane_from_memory(
        &mut self,
        destination: VectorRegister,
        source: VectorRegister,
        source_memory: Memory,
        to: u8,
        zeroed: u8,
    ) {
        self.encode_vex(
            OpcodeMap::Map0F3A,
            1,
            false,
            false,
            0x21,
            destination.0,
            source.0,
            VectorOrGeneral::Memory(source_memory),
            &[(to & 3) << 4 | (zeroed & 15)],
        );
    }

    /// `vextractps`: число места `lane` регистра `source` — 4 байта в память.
    pub fn extract_float_lane_to_memory(
        &mut self,
        destination: Memory,
        source: VectorRegister,
        lane: u8,
    ) {
        self.encode_vex(
            OpcodeMap::Map0F3A,
            1,
            false,
            false,
            0x17,
            source.0,
            0,
            VectorOrGeneral::Memory(destination),
            &[lane & 3],
        );
    }

    /// `vcmpss`/`vcmpsd`: маска сравнения (все единицы — «истина») в младшее место
    /// `destination`; `predicate` — условие AVX (0 — равно, 1 — меньше, 2 — не больше,
    /// 4 — не равно или «не число»).
    pub fn compare_floats_to_mask(
        &mut self,
        kind: FloatKind,
        destination: VectorRegister,
        left: VectorRegister,
        right: VectorRegister,
        predicate: u8,
    ) {
        self.encode_vex(
            OpcodeMap::Map0F,
            kind.prefix_field(),
            false,
            false,
            0xC2,
            destination.0,
            left.0,
            VectorOrGeneral::Vector(right),
            &[predicate],
        );
    }

    /// `vblendvps`/`vblendvpd`: каждое место — из `if_set`, если знаковый бит места `mask`
    /// поднят, иначе из `if_clear`.
    pub fn blend_floats(
        &mut self,
        kind: FloatKind,
        destination: VectorRegister,
        if_clear: VectorRegister,
        if_set: VectorRegister,
        mask: VectorRegister,
    ) {
        let opcode = if kind == FloatKind::Double {
            0x4B
        } else {
            0x4A
        };
        self.encode_vex(
            OpcodeMap::Map0F3A,
            1,
            false,
            false,
            opcode,
            destination.0,
            if_clear.0,
            VectorOrGeneral::Vector(if_set),
            &[mask.0 << 4],
        );
    }

    /// `vxorps x, x, x`: обнуляет регистр.
    pub fn zero_vector(&mut self, register: VectorRegister) {
        self.float_operation(
            FloatOperation::Xor,
            FloatKind::PackedSingle,
            register,
            register,
            register,
        );
    }
}

/// Поле reg команды: регистр или расширение кода операции (`/n`).
#[derive(Debug, Clone, Copy)]
enum Reg {
    Register(Register),
    Extension(u8),
}

impl Reg {
    fn number(self) -> u8 {
        match self {
            Reg::Register(register) => register.number(),
            Reg::Extension(extension) => extension,
        }
    }
}

/// Какие операнды — байтовые регистры (им может понадобиться REX).
#[derive(Debug, Clone, Copy)]
enum ByteRegisters {
    No,
    Operand,
    Both,
}

/// Операнд r/m команды VEX: регистр SIMD, регистр общего назначения или память.
#[derive(Debug, Clone, Copy)]
enum VectorOrGeneral {
    Vector(VectorRegister),
    General(Register),
    Memory(Memory),
}

/// Регистр общего назначения с тем же номером (0–7): кодирование поля r/m одинаково.
fn general_alias(number: u8) -> Register {
    [
        Register::Rax,
        Register::Rcx,
        Register::Rdx,
        Register::Rbx,
        Register::Rsp,
        Register::Rbp,
        Register::Rsi,
        Register::Rdi,
    ][number as usize]
}
