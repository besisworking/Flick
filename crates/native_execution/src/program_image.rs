//! Программа своего генератора байтами (`flick build`): код, таблица функций среды по
//! именам, адреса для пересчёта, места остановок и вызовов, подпись точки входа.
//!
//! Всё — числа по 4 байта (little-endian) и строки «длина + UTF-8» после метки
//! `FLICKIMG` и номера версии. Загружает такую программу тот же `flick`, что её собрал
//! (таблица среды ищется по именам, так что порядок функций среды не важен).

use intermediate_representation::{IntegerType, IrType};

use super::{ExecutionError, OwnProgram};

const MARK: &[u8; 8] = b"FLICKIMG";
const VERSION: u32 = 1;

pub(crate) fn encode(program: &OwnProgram) -> Result<Vec<u8>, ExecutionError> {
    let mut writer = Writer::default();
    writer.bytes.extend_from_slice(MARK);
    writer.number(VERSION);
    writer.string(&program.name);
    writer.number(program.parameter_types.len() as u32);
    for parameter in &program.parameter_types {
        writer.ir_type(parameter)?;
    }
    writer.ir_type(&program.return_type)?;
    writer.number(program.entry);
    writer.number(program.bytes.len() as u32);
    writer.bytes.extend_from_slice(&program.bytes);
    writer.number(program.external_slots.len() as u32);
    for (offset, name) in &program.external_slots {
        writer.number(*offset);
        writer.string(name);
    }
    writer.number(program.absolute_addresses.len() as u32);
    for offset in &program.absolute_addresses {
        writer.number(*offset);
    }
    writer.number(program.call_sites.len() as u32);
    for (from, to, site) in &program.call_sites {
        writer.number(*from);
        writer.number(*to);
        writer.number(*site);
    }
    writer.number(program.trap_sites.len() as u32);
    for site in &program.trap_sites {
        writer.string(site);
    }
    Ok(writer.bytes)
}

pub(crate) fn decode(image: &[u8]) -> Result<OwnProgram, String> {
    let mut reader = Reader { image, at: 0 };
    if reader.take(MARK.len())? != MARK {
        return Err("this is not a Flick program".to_string());
    }
    let version = reader.number()?;
    if version != VERSION {
        return Err(format!(
            "the program was built by another version of Flick (image version {version})"
        ));
    }
    let name = reader.string()?;
    let parameter_count = reader.number()?;
    let parameter_types = (0..parameter_count)
        .map(|_| reader.ir_type())
        .collect::<Result<Vec<_>, _>>()?;
    let return_type = reader.ir_type()?;
    let entry = reader.number()?;
    let code_size = reader.number()? as usize;
    let bytes = reader.take(code_size)?.to_vec();
    let slot_count = reader.number()?;
    let external_slots = (0..slot_count)
        .map(|_| Ok((reader.number()?, reader.string()?)))
        .collect::<Result<Vec<_>, String>>()?;
    let absolute_count = reader.number()?;
    let absolute_addresses = (0..absolute_count)
        .map(|_| reader.number())
        .collect::<Result<Vec<_>, _>>()?;
    let call_count = reader.number()?;
    let call_sites = (0..call_count)
        .map(|_| Ok((reader.number()?, reader.number()?, reader.number()?)))
        .collect::<Result<Vec<_>, String>>()?;
    let trap_count = reader.number()?;
    let trap_sites = (0..trap_count)
        .map(|_| reader.string())
        .collect::<Result<Vec<_>, _>>()?;
    if reader.at != image.len() {
        return Err("the program has extra bytes at the end".to_string());
    }
    if entry as usize >= bytes.len() {
        return Err("the program's entry is outside its code".to_string());
    }
    Ok(OwnProgram {
        bytes,
        entry,
        external_slots,
        absolute_addresses,
        call_sites,
        trap_sites,
        parameter_types,
        return_type,
        name,
    })
}

#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    fn number(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn string(&mut self, text: &str) {
        self.number(text.len() as u32);
        self.bytes.extend_from_slice(text.as_bytes());
    }

    /// Типы точки входа: то, что можно передать из командной строки и вернуть.
    fn ir_type(&mut self, ir_type: &IrType) -> Result<(), ExecutionError> {
        match ir_type {
            IrType::Unit => self.bytes.push(0),
            IrType::Boolean => self.bytes.push(1),
            IrType::Integer(integer) => {
                self.bytes.push(2);
                self.number(integer.bits);
                self.bytes.push(u8::from(integer.is_signed));
            }
            IrType::Float32 => self.bytes.push(3),
            IrType::Float64 => self.bytes.push(4),
            IrType::Text => self.bytes.push(5),
            IrType::Array(element) => {
                self.bytes.push(6);
                self.ir_type(element)?;
            }
            other => {
                return Err(ExecutionError::Setup(format!(
                    "a built program's entry cannot take or return `{other:?}`"
                )));
            }
        }
        Ok(())
    }
}

struct Reader<'a> {
    image: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, count: usize) -> Result<&[u8], String> {
        let end = self
            .at
            .checked_add(count)
            .ok_or("the program is cut short")?;
        let part = self
            .image
            .get(self.at..end)
            .ok_or("the program is cut short")?;
        self.at = end;
        Ok(part)
    }

    fn number(&mut self) -> Result<u32, String> {
        let part = self.take(4)?;
        Ok(u32::from_le_bytes([part[0], part[1], part[2], part[3]]))
    }

    fn byte(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn string(&mut self) -> Result<String, String> {
        let length = self.number()? as usize;
        String::from_utf8(self.take(length)?.to_vec())
            .map_err(|_| "the program has a broken name".to_string())
    }

    fn ir_type(&mut self) -> Result<IrType, String> {
        Ok(match self.byte()? {
            0 => IrType::Unit,
            1 => IrType::Boolean,
            2 => {
                let bits = self.number()?;
                let is_signed = self.byte()? != 0;
                IrType::Integer(IntegerType { bits, is_signed })
            }
            3 => IrType::Float32,
            4 => IrType::Float64,
            5 => IrType::Text,
            6 => IrType::Array(Box::new(self.ir_type()?)),
            other => return Err(format!("the program has an unknown type ({other})")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_survive_the_trip_through_bytes() {
        let program = OwnProgram {
            bytes: vec![0x55, 0x48, 0x89, 0xE5, 0xC3],
            entry: 4,
            external_slots: vec![(16, "flick_runtime_print".to_string())],
            absolute_addresses: vec![24, 32],
            call_sites: vec![(1, 2, 3)],
            trap_sites: vec!["main.flick:3:5".to_string()],
            parameter_types: vec![IrType::Array(Box::new(IrType::Text))],
            return_type: IrType::Integer(IntegerType {
                bits: 32,
                is_signed: true,
            }),
            name: "game.Main".to_string(),
        };
        let image = encode(&program).expect("encoded");
        assert_eq!(decode(&image), Ok(program));
        assert!(decode(&image[..image.len() - 1]).is_err());
        assert!(decode(b"something else").is_err());
    }
}
