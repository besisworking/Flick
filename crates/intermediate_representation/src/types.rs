//! Типы IR. Обобщений и `distinct`-типов здесь уже нет: `Nanoseconds` стал `u64`,
//! `Option<int32>` — отдельной раскладкой перечисления.

use crate::{EnumId, StructId};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IrType {
    /// Отсутствие значения (`void`).
    Unit,
    Boolean,
    Integer(IntegerType),
    Float32,
    Float64,
    Text,
    Struct(StructId),
    Enum(EnumId),
    /// Ручка массива: где лежат элементы и сколько их. Сами элементы — в памяти.
    Array(Box<IrType>),
    /// Адрес значения этого типа в памяти.
    Pointer(Box<IrType>),
    /// Регион памяти (`memory-model-v1.md`): ручка, через которую выделяется память.
    Region,
    /// Вектор SIMD из 2, 3 или 4 чисел `float32` (`vector3_float32`). В машинном коде —
    /// один регистр на 4 числа; в памяти `vector2` занимает 8 байт, `vector4` — 16 байт с
    /// выравниванием 16, `vector3` — выравнивание 16 и 12 байт в структуре (хвост — следующему
    /// полю, как std430), 16 байт как элемент массива.
    Vector(u8),
    /// Функция как значение: адрес её кода. Параметры — уже в виде передачи (`exclusive` —
    /// указатель), как у самой функции.
    Function(Box<FunctionPointerType>),
}

/// Подпись функции-значения.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FunctionPointerType {
    pub parameters: Vec<IrType>,
    pub return_type: IrType,
}

/// Целое: ширина в битах и знак. `index` — это `u64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IntegerType {
    pub bits: u32,
    pub is_signed: bool,
}

impl IntegerType {
    pub const INDEX: IntegerType = IntegerType {
        bits: 64,
        is_signed: false,
    };
    pub const TAG: IntegerType = IntegerType {
        bits: 32,
        is_signed: false,
    };
    /// Байт: элемент `text.Bytes()`.
    pub const UINT8: IntegerType = IntegerType {
        bits: 8,
        is_signed: false,
    };
    /// Код символа Unicode: переменная цикла `for (let c in text.Characters())`.
    pub const UINT32: IntegerType = IntegerType {
        bits: 32,
        is_signed: false,
    };

    pub fn minimum(self) -> i128 {
        if self.is_signed {
            -(1i128 << (self.bits - 1))
        } else {
            0
        }
    }

    pub fn maximum(self) -> i128 {
        if self.is_signed {
            (1i128 << (self.bits - 1)) - 1
        } else {
            (1i128 << self.bits) - 1
        }
    }

    pub fn contains(self, value: i128) -> bool {
        self.minimum() <= value && value <= self.maximum()
    }

    /// Заворачивает число в диапазон типа, как это делает процессор.
    pub fn wrap(self, value: i128) -> i128 {
        let modulus = 1i128 << self.bits;
        let unsigned = value.rem_euclid(modulus);
        if self.is_signed && unsigned > self.maximum() {
            unsigned - modulus
        } else {
            unsigned
        }
    }

    pub fn name(self) -> String {
        format!("{}{}", if self.is_signed { "i" } else { "u" }, self.bits)
    }
}

impl IrType {
    pub fn integer(bits: u32, is_signed: bool) -> IrType {
        IrType::Integer(IntegerType { bits, is_signed })
    }

    pub fn pointer_to(target: IrType) -> IrType {
        IrType::Pointer(Box::new(target))
    }

    /// Тип, на который указывает указатель.
    pub fn pointee(&self) -> Option<&IrType> {
        match self {
            IrType::Pointer(target) => Some(target),
            _ => None,
        }
    }
}
