//! Программа внутри исполняемого файла (`flick build`).
//!
//! Готовая программа — это исполняемый файл среды выполнения Flick (сам `flick`) с
//! байтами программы внутри. Запустившись, файл находит в себе эти байты и выполняет
//! программу вместо того, чтобы быть компилятором.
//!
//! - **PE (Windows)**: байты — в новой секции `.flick` (данные, только чтение). Заголовки
//!   правятся по месту: число секций, размер образа, размер данных; контрольная сумма
//!   обнуляется (её проверяют только у драйверов). Подпись файла, если была, снимается:
//!   она бы всё равно стала неверной.
//! - **ELF (Linux)**: байты дописываются в конец файла (загрузчику они не мешают), за ними —
//!   их длина и метка `FLICKPRG`.
//!
//! Внешний компоновщик не нужен: PE пишется здесь же, байт за байтом.

use std::io::{Read, Seek, SeekFrom};

/// Имя секции PE с программой.
const SECTION_NAME: [u8; 8] = *b".flick\0\0";
/// Метка в конце файла ELF.
const TRAILER_MARK: [u8; 8] = *b"FLICKPRG";

/// Исполняемый файл `host` с программой `payload` внутри.
pub fn attach(host: &[u8], payload: &[u8]) -> Result<Vec<u8>, String> {
    if host.starts_with(b"MZ") {
        attach_to_pe(host, payload)
    } else if host.starts_with(b"\x7fELF") {
        let mut file = host.to_vec();
        if find_in_elf(host).is_some() {
            return Err("the host executable already carries a program".to_string());
        }
        file.extend_from_slice(payload);
        file.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        file.extend_from_slice(&TRAILER_MARK);
        Ok(file)
    } else {
        Err("the host is neither a PE nor an ELF executable".to_string())
    }
}

/// Программа внутри файла, если она есть (по всему файлу в памяти).
pub fn find(file: &[u8]) -> Option<&[u8]> {
    if file.starts_with(b"MZ") {
        let headers = PeHeaders::read(file).ok()?;
        let section = headers
            .sections
            .iter()
            .find(|section| section.name == SECTION_NAME)?;
        let start = section.raw_offset as usize;
        file.get(start..start + section.virtual_size as usize)
    } else {
        find_in_elf(file)
    }
}

/// Программа внутри исполняемого файла по пути `path`, если она есть. Читаются только
/// заголовки (или хвост) и сама программа — не весь файл.
pub fn find_in_file(path: &std::path::Path) -> std::io::Result<Option<Vec<u8>>> {
    let mut file = std::fs::File::open(path)?;
    let length = file.metadata()?.len();
    let mut start = [0u8; 4];
    if file.read_exact(&mut start).is_err() {
        return Ok(None);
    }
    if &start[..2] == b"MZ" {
        // Заголовки PE — в первых 4 КБ (у `flick` — в первом килобайте).
        let mut headers = vec![0u8; length.min(64 * 1024) as usize];
        file.seek(SeekFrom::Start(0))?;
        file.read_exact(&mut headers)?;
        let Ok(parsed) = PeHeaders::read(&headers) else {
            return Ok(None);
        };
        let Some(section) = parsed
            .sections
            .iter()
            .find(|section| section.name == SECTION_NAME)
        else {
            return Ok(None);
        };
        let mut payload = vec![0u8; section.virtual_size as usize];
        file.seek(SeekFrom::Start(u64::from(section.raw_offset)))?;
        file.read_exact(&mut payload)?;
        return Ok(Some(payload));
    }
    if start != *b"\x7fELF" || length < 16 {
        return Ok(None);
    }
    let mut trailer = [0u8; 16];
    file.seek(SeekFrom::Start(length - 16))?;
    file.read_exact(&mut trailer)?;
    if trailer[8..] != TRAILER_MARK {
        return Ok(None);
    }
    let size = u64::from_le_bytes(trailer[..8].try_into().unwrap_or_default());
    if size > length - 16 {
        return Ok(None);
    }
    let mut payload = vec![0u8; size as usize];
    file.seek(SeekFrom::Start(length - 16 - size))?;
    file.read_exact(&mut payload)?;
    Ok(Some(payload))
}

fn find_in_elf(file: &[u8]) -> Option<&[u8]> {
    let length = file.len();
    if length < 16 || file[length - 8..] != TRAILER_MARK {
        return None;
    }
    let size = u64::from_le_bytes(file[length - 16..length - 8].try_into().ok()?) as usize;
    let end = length - 16;
    file.get(end.checked_sub(size)?..end)
}

// ----- PE -----

/// Заголовок секции PE (40 байт).
#[derive(Debug, Clone)]
struct Section {
    name: [u8; 8],
    virtual_size: u32,
    virtual_address: u32,
    raw_size: u32,
    raw_offset: u32,
}

/// Нужное из заголовков PE32+.
struct PeHeaders {
    /// Смещения полей в файле.
    coff: usize,
    optional: usize,
    section_table: usize,
    file_alignment: u32,
    section_alignment: u32,
    size_of_headers: u32,
    sections: Vec<Section>,
}

fn read_u16(bytes: &[u8], at: usize) -> Result<u16, String> {
    bytes
        .get(at..at + 2)
        .map(|part| u16::from_le_bytes([part[0], part[1]]))
        .ok_or_else(|| "the PE headers are cut short".to_string())
}

fn read_u32(bytes: &[u8], at: usize) -> Result<u32, String> {
    bytes
        .get(at..at + 4)
        .map(|part| u32::from_le_bytes([part[0], part[1], part[2], part[3]]))
        .ok_or_else(|| "the PE headers are cut short".to_string())
}

fn write_u16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn align(value: u32, alignment: u32) -> u32 {
    value.div_ceil(alignment.max(1)) * alignment.max(1)
}

impl PeHeaders {
    fn read(file: &[u8]) -> Result<PeHeaders, String> {
        let pe = read_u32(file, 0x3C)? as usize;
        if file.get(pe..pe + 4) != Some(b"PE\0\0") {
            return Err("there is no PE signature".to_string());
        }
        let coff = pe + 4;
        let section_count = read_u16(file, coff + 2)? as usize;
        let optional_size = read_u16(file, coff + 16)? as usize;
        let optional = coff + 20;
        // PE32+ (0x20B): программы Flick — только 64-битные.
        if read_u16(file, optional)? != 0x20B {
            return Err("only 64-bit (PE32+) executables can carry a program".to_string());
        }
        let section_table = optional + optional_size;
        let sections = (0..section_count)
            .map(|index| {
                let at = section_table + 40 * index;
                let name = file
                    .get(at..at + 8)
                    .ok_or("the section table is cut short")?;
                Ok(Section {
                    name: name.try_into().map_err(|_| "a bad section name")?,
                    virtual_size: read_u32(file, at + 8)?,
                    virtual_address: read_u32(file, at + 12)?,
                    raw_size: read_u32(file, at + 16)?,
                    raw_offset: read_u32(file, at + 20)?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(PeHeaders {
            coff,
            optional,
            section_table,
            section_alignment: read_u32(file, optional + 32)?,
            file_alignment: read_u32(file, optional + 36)?,
            size_of_headers: read_u32(file, optional + 60)?,
            sections,
        })
    }
}

fn attach_to_pe(host: &[u8], payload: &[u8]) -> Result<Vec<u8>, String> {
    let headers = PeHeaders::read(host)?;
    if headers
        .sections
        .iter()
        .any(|section| section.name == SECTION_NAME)
    {
        return Err("the host executable already carries a program".to_string());
    }
    // Место под ещё один заголовок секции — до конца заголовков и до первой секции.
    let new_header = headers.section_table + 40 * headers.sections.len();
    let first_raw = headers
        .sections
        .iter()
        .filter(|section| section.raw_size > 0)
        .map(|section| section.raw_offset as usize)
        .min()
        .unwrap_or(headers.size_of_headers as usize);
    if new_header + 40 > (headers.size_of_headers as usize).min(first_raw) {
        return Err("the host executable has no room for one more section header".to_string());
    }
    let raw_end = headers
        .sections
        .iter()
        .map(|section| section.raw_offset + section.raw_size)
        .max()
        .unwrap_or(headers.size_of_headers);
    let virtual_end = headers
        .sections
        .iter()
        .map(|section| section.virtual_address + section.virtual_size.max(section.raw_size))
        .max()
        .unwrap_or(headers.size_of_headers);
    let payload_size =
        u32::try_from(payload.len()).map_err(|_| "the program is larger than 4 GB")?;
    let raw_offset = align(raw_end, headers.file_alignment);
    let raw_size = align(payload_size, headers.file_alignment);
    let virtual_address = align(virtual_end, headers.section_alignment);
    // Всё после последней секции (подпись и прочие хвосты) отбрасывается.
    let mut file = host[..raw_end as usize].to_vec();
    file.resize(raw_offset as usize, 0);
    file.extend_from_slice(payload);
    file.resize((raw_offset + raw_size) as usize, 0);
    // Заголовок секции.
    let mut section = [0u8; 40];
    section[..8].copy_from_slice(&SECTION_NAME);
    write_u32(&mut section, 8, payload_size);
    write_u32(&mut section, 12, virtual_address);
    write_u32(&mut section, 16, raw_size);
    write_u32(&mut section, 20, raw_offset);
    // Данные, только чтение.
    write_u32(&mut section, 36, 0x0000_0040 | 0x4000_0000);
    file[new_header..new_header + 40].copy_from_slice(&section);
    let section_count = headers.sections.len() as u16 + 1;
    write_u16(&mut file, headers.coff + 2, section_count);
    let optional = headers.optional;
    let initialized = read_u32(&file, optional + 8)?;
    write_u32(
        &mut file,
        optional + 8,
        initialized.saturating_add(raw_size),
    );
    write_u32(
        &mut file,
        optional + 56,
        align(virtual_address + payload_size, headers.section_alignment),
    );
    // Контрольная сумма — ноль; каталог подписи (номер 4: смещение 112 + 8 × 4) — пуст.
    write_u32(&mut file, optional + 64, 0);
    let directory_count = read_u32(&file, optional + 108)?;
    if directory_count > 4 {
        write_u32(&mut file, optional + 112 + 32, 0);
        write_u32(&mut file, optional + 112 + 36, 0);
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Маленький PE32+ с одной секцией `.text`: заголовки — 0x400 байт, выравнивание файла
    /// 0x200, образа — 0x1000.
    fn small_pe() -> Vec<u8> {
        let mut file = vec![0u8; 0x600];
        file[..2].copy_from_slice(b"MZ");
        write_u32(&mut file, 0x3C, 0x80);
        file[0x80..0x84].copy_from_slice(b"PE\0\0");
        let coff = 0x84;
        write_u16(&mut file, coff, 0x8664);
        write_u16(&mut file, coff + 2, 1);
        write_u16(&mut file, coff + 16, 240);
        let optional = coff + 20;
        write_u16(&mut file, optional, 0x20B);
        write_u32(&mut file, optional + 8, 0);
        write_u32(&mut file, optional + 32, 0x1000);
        write_u32(&mut file, optional + 36, 0x200);
        write_u32(&mut file, optional + 56, 0x2000);
        write_u32(&mut file, optional + 60, 0x400);
        write_u32(&mut file, optional + 64, 0x1234);
        write_u32(&mut file, optional + 108, 16);
        let table = optional + 240;
        file[table..table + 8].copy_from_slice(b".text\0\0\0");
        write_u32(&mut file, table + 8, 0x10);
        write_u32(&mut file, table + 12, 0x1000);
        write_u32(&mut file, table + 16, 0x200);
        write_u32(&mut file, table + 20, 0x400);
        file[0x400] = 0xC3;
        file
    }

    #[test]
    fn a_pe_gets_a_flick_section() {
        let host = small_pe();
        let payload: Vec<u8> = (0..1000).map(|value| (value % 251) as u8).collect();
        let built = attach(&host, &payload).expect("attached");
        assert_eq!(find(&built), Some(&payload[..]));
        let headers = PeHeaders::read(&built).expect("readable");
        assert_eq!(headers.sections.len(), 2);
        let section = &headers.sections[1];
        assert_eq!(section.virtual_address, 0x2000);
        assert_eq!(section.raw_offset, 0x600);
        assert_eq!(section.raw_size, 0x400);
        // Размер образа — до конца новой секции; контрольная сумма — ноль.
        assert_eq!(read_u32(&built, headers.optional + 56), Ok(0x3000));
        assert_eq!(read_u32(&built, headers.optional + 64), Ok(0));
        assert_eq!(built.len(), 0xA00);
        // Код хозяина цел; второй раз программу не вложить.
        assert_eq!(built[0x400], 0xC3);
        assert!(attach(&built, &payload).is_err());
        assert_eq!(find(&host), None);
    }

    #[test]
    fn an_elf_gets_a_tail() {
        let mut host = b"\x7fELF".to_vec();
        host.extend_from_slice(&[7u8; 100]);
        let payload = b"program bytes".to_vec();
        let built = attach(&host, &payload).expect("attached");
        assert_eq!(&built[..host.len()], &host[..]);
        assert_eq!(find(&built), Some(&payload[..]));
        assert_eq!(find(&host), None);
        assert!(attach(&built, &payload).is_err());
    }

    #[test]
    fn files_are_read_without_loading_them_whole() {
        let directory =
            std::env::temp_dir().join(format!("flick-executable-image-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("a directory");
        let payload = b"the program".to_vec();
        for (name, host) in [("pe", small_pe()), ("elf", b"\x7fELF0123456789".to_vec())] {
            let path = directory.join(name);
            std::fs::write(&path, attach(&host, &payload).expect("attached")).expect("written");
            assert_eq!(find_in_file(&path).expect("read"), Some(payload.clone()));
            std::fs::write(&path, &host).expect("written");
            assert_eq!(find_in_file(&path).expect("read"), None);
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn other_files_are_refused() {
        assert!(attach(b"#!/bin/sh", b"x").is_err());
        assert_eq!(find(b"plain text"), None);
    }
}
