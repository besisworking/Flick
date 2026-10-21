//! Места в тексте: у компилятора — байты, у редактора — строка и номер знака в UTF-16
//! (так считает протокол редактора по умолчанию).

/// Байт → (строка с 0, знак UTF-16 с 0).
pub fn position_of(text: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(text.len());
    let before = &text[..floor_boundary(text, offset)];
    let line = before.matches('\n').count();
    let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
    let character = before[line_start..].encode_utf16().count();
    (line, character)
}

/// (строка, знак UTF-16) → байт; за концом строки — её конец.
pub fn offset_of(text: &str, line: usize, character: usize) -> usize {
    let mut line_start = 0;
    for _ in 0..line {
        match text[line_start..].find('\n') {
            Some(newline) => line_start += newline + 1,
            None => return text.len(),
        }
    }
    let line_end = text[line_start..]
        .find('\n')
        .map_or(text.len(), |newline| line_start + newline);
    let mut units = 0;
    for (index, symbol) in text[line_start..line_end].char_indices() {
        if units >= character {
            return line_start + index;
        }
        units += symbol.len_utf16();
    }
    line_end
}

fn floor_boundary(text: &str, mut offset: usize) -> usize {
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_count_utf16_units() {
        let text = "let a = 1\nlet ё = \"😀x\"\n";
        assert_eq!(position_of(text, 0), (0, 0));
        assert_eq!(position_of(text, 10), (1, 0));
        let x = text.find('x').unwrap();
        // `let ё = "` — 9 знаков, эмодзи — 2 единицы UTF-16.
        assert_eq!(position_of(text, x), (1, 11));
        assert_eq!(offset_of(text, 1, 11), x);
        assert_eq!(offset_of(text, 0, 100), 9);
        assert_eq!(offset_of(text, 9, 0), text.len());
    }
}
