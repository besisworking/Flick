//! Программа своего генератора байтами (`flick build`): код, таблица функций среды по
//! именам, адреса для пересчёта, места остановок и вызовов, подпись точки входа и план
//! видеокарты (`GpuSetup`), если он есть.
//!
//! Всё — числа по 4 байта (little-endian) и строки «длина + UTF-8» после метки
//! `FLICKIMG` и номера версии. Загружает такую программу среда той же версии Flick, что её
//! собрала (`flick_runtime` или сам `flick`; таблица среды ищется по именам, так что
//! порядок функций среды не важен). Без перевода в машинный код (`compiler`) здесь только
//! чтение.

#[cfg(feature = "compiler")]
use intermediate_representation::IrType;

#[cfg(feature = "compiler")]
use super::ExecutionError;
use super::OwnProgram;
use crate::image_bytes::Reader;
#[cfg(feature = "compiler")]
use crate::image_bytes::Writer;

const MARK: &[u8; 8] = b"FLICKIMG";
const VERSION: u32 = 2;

#[cfg(feature = "compiler")]
pub(crate) fn encode(program: &OwnProgram) -> Result<Vec<u8>, ExecutionError> {
    let mut writer = Writer::default();
    writer.bytes.extend_from_slice(MARK);
    writer.number(VERSION);
    writer.string(&program.name);
    writer.number(program.parameter_types.len() as u32);
    let entry_type = |ir_type: &IrType| {
        ExecutionError::Setup(format!(
            "a built program's entry cannot take or return `{ir_type:?}`"
        ))
    };
    for parameter in &program.parameter_types {
        writer
            .ir_type(parameter)
            .ok_or_else(|| entry_type(parameter))?;
    }
    writer
        .ir_type(&program.return_type)
        .ok_or_else(|| entry_type(&program.return_type))?;
    writer.number(program.entry);
    writer.chunk(&program.bytes);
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
    // План видеокарты (`GpuSetup::encode`), если у программы есть ядра или шейдеры.
    writer.flag(program.gpu.is_some());
    writer.chunk(program.gpu.as_deref().unwrap_or_default());
    Ok(writer.bytes)
}

pub(crate) fn decode(image: &[u8]) -> Result<OwnProgram, String> {
    let mut reader = Reader::new(image);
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
    let parameter_count = reader.count()?;
    let parameter_types = (0..parameter_count)
        .map(|_| reader.ir_type())
        .collect::<Result<Vec<_>, _>>()?;
    let return_type = reader.ir_type()?;
    let entry = reader.number()?;
    let bytes = reader.chunk()?.to_vec();
    let slot_count = reader.count()?;
    let external_slots = (0..slot_count)
        .map(|_| Ok((reader.number()?, reader.string()?)))
        .collect::<Result<Vec<_>, String>>()?;
    let absolute_count = reader.count()?;
    let absolute_addresses = (0..absolute_count)
        .map(|_| reader.number())
        .collect::<Result<Vec<_>, _>>()?;
    let call_count = reader.count()?;
    let call_sites = (0..call_count)
        .map(|_| Ok((reader.number()?, reader.number()?, reader.number()?)))
        .collect::<Result<Vec<_>, String>>()?;
    let trap_count = reader.count()?;
    let trap_sites = (0..trap_count)
        .map(|_| reader.string())
        .collect::<Result<Vec<_>, _>>()?;
    let has_gpu = reader.flag()?;
    let gpu = reader.chunk()?.to_vec();
    if !reader.is_at_end() {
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
        gpu: has_gpu.then_some(gpu),
    })
}

#[cfg(all(test, feature = "compiler"))]
mod tests {
    use super::*;
    use intermediate_representation::IntegerType;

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
            gpu: Some(vec![1, 2, 3]),
        };
        let image = encode(&program).expect("encoded");
        assert_eq!(decode(&image), Ok(program));
        assert!(decode(&image[..image.len() - 1]).is_err());
        assert!(decode(b"something else").is_err());
    }
}
