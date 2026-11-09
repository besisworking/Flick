//! Байты готовой программы: числа little-endian и строки «длина + UTF-8».

use intermediate_representation::{EnumId, IntegerType, IrType, StructId};

#[derive(Default)]
pub(crate) struct Writer {
    pub(crate) bytes: Vec<u8>,
}

impl Writer {
    pub(crate) fn number(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub(crate) fn wide(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub(crate) fn flag(&mut self, value: bool) {
        self.bytes.push(u8::from(value));
    }

    pub(crate) fn byte(&mut self, value: u8) {
        self.bytes.push(value);
    }

    pub(crate) fn string(&mut self, text: &str) {
        self.number(text.len() as u32);
        self.bytes.extend_from_slice(text.as_bytes());
    }

    pub(crate) fn optional_number(&mut self, value: Option<u32>) {
        self.flag(value.is_some());
        self.number(value.unwrap_or(0));
    }

    pub(crate) fn optional_wide(&mut self, value: Option<u64>) {
        self.flag(value.is_some());
        self.wide(value.unwrap_or(0));
    }

    #[cfg(feature = "compiler")]
    pub(crate) fn chunk(&mut self, bytes: &[u8]) {
        self.number(bytes.len() as u32);
        self.bytes.extend_from_slice(bytes);
    }

    /// Тип IR без имён: номера структур и перечислений — те же, что в модуле, из которого
    /// собрана программа. Функции-значения и регионы не пишутся (`None`).
    pub(crate) fn ir_type(&mut self, ir_type: &IrType) -> Option<()> {
        match ir_type {
            IrType::Unit => self.byte(0),
            IrType::Boolean => self.byte(1),
            IrType::Integer(integer) => {
                self.byte(2);
                self.number(integer.bits);
                self.flag(integer.is_signed);
            }
            IrType::Float32 => self.byte(3),
            IrType::Float64 => self.byte(4),
            IrType::Text => self.byte(5),
            IrType::Array(element) => {
                self.byte(6);
                self.ir_type(element)?;
            }
            IrType::Struct(id) => {
                self.byte(7);
                self.number(id.0 as u32);
            }
            IrType::Enum(id) => {
                self.byte(8);
                self.number(id.0 as u32);
            }
            IrType::Vector(count) => {
                self.byte(9);
                self.byte(*count);
            }
            IrType::Pointer(target) => {
                self.byte(10);
                self.ir_type(target)?;
            }
            IrType::Region | IrType::Function(_) => return None,
        }
        Some(())
    }
}

pub(crate) struct Reader<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader { bytes, at: 0 }
    }

    pub(crate) fn take(&mut self, count: usize) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(count)
            .ok_or("the program is cut short")?;
        let part = self
            .bytes
            .get(self.at..end)
            .ok_or("the program is cut short")?;
        self.at = end;
        Ok(part)
    }

    pub(crate) fn is_at_end(&self) -> bool {
        self.at == self.bytes.len()
    }

    pub(crate) fn number(&mut self) -> Result<u32, String> {
        let part = self.take(4)?;
        Ok(u32::from_le_bytes([part[0], part[1], part[2], part[3]]))
    }

    pub(crate) fn wide(&mut self) -> Result<u64, String> {
        let part = self.take(8)?;
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(part);
        Ok(u64::from_le_bytes(bytes))
    }

    pub(crate) fn byte(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn flag(&mut self) -> Result<bool, String> {
        Ok(self.byte()? != 0)
    }

    pub(crate) fn string(&mut self) -> Result<String, String> {
        let length = self.number()? as usize;
        String::from_utf8(self.take(length)?.to_vec())
            .map_err(|_| "the program has a broken name".to_string())
    }

    pub(crate) fn optional_number(&mut self) -> Result<Option<u32>, String> {
        let is_present = self.flag()?;
        let value = self.number()?;
        Ok(is_present.then_some(value))
    }

    pub(crate) fn optional_wide(&mut self) -> Result<Option<u64>, String> {
        let is_present = self.flag()?;
        let value = self.wide()?;
        Ok(is_present.then_some(value))
    }

    pub(crate) fn chunk(&mut self) -> Result<&'a [u8], String> {
        let length = self.number()? as usize;
        self.take(length)
    }

    /// Сколько элементов: число, не больше оставшихся байтов (защита от испорченных байтов).
    pub(crate) fn count(&mut self) -> Result<usize, String> {
        let count = self.number()? as usize;
        if count > self.bytes.len() - self.at {
            return Err("the program is cut short".to_string());
        }
        Ok(count)
    }

    pub(crate) fn ir_type(&mut self) -> Result<IrType, String> {
        Ok(match self.byte()? {
            0 => IrType::Unit,
            1 => IrType::Boolean,
            2 => {
                let bits = self.number()?;
                let is_signed = self.flag()?;
                IrType::Integer(IntegerType { bits, is_signed })
            }
            3 => IrType::Float32,
            4 => IrType::Float64,
            5 => IrType::Text,
            6 => IrType::Array(Box::new(self.ir_type()?)),
            7 => IrType::Struct(StructId(self.number()? as usize)),
            8 => IrType::Enum(EnumId(self.number()? as usize)),
            9 => IrType::Vector(self.byte()?),
            10 => IrType::Pointer(Box::new(self.ir_type()?)),
            other => return Err(format!("the program has an unknown type ({other})")),
        })
    }
}
