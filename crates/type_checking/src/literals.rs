//! Значения числовых литералов: `1_000`, `0xFF`, `0b1010`, `1.5e-3`.

/// Значение целого литерала. `None`, если число не помещается даже в 128 бит.
pub(crate) fn parse_integer(text: &str) -> Option<u128> {
    let digits: String = text.chars().filter(|character| *character != '_').collect();
    if let Some(hexadecimal) = digits.strip_prefix("0x") {
        u128::from_str_radix(hexadecimal, 16).ok()
    } else if let Some(binary) = digits.strip_prefix("0b") {
        u128::from_str_radix(binary, 2).ok()
    } else {
        digits.parse().ok()
    }
}

/// Значение дробного литерала в `float32` (ближайшее к записанному, бесконечность — если
/// число больше всех `float32`).
pub(crate) fn parse_float32(text: &str) -> Option<f32> {
    let digits: String = text.chars().filter(|character| *character != '_').collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_literals_in_all_bases() {
        assert_eq!(parse_integer("1_000"), Some(1000));
        assert_eq!(parse_integer("0xFF_00"), Some(0xFF00));
        assert_eq!(parse_integer("0b1010_0101"), Some(0b1010_0101));
        assert_eq!(
            parse_integer("340282366920938463463374607431768211456"),
            None
        );
    }

    #[test]
    fn float_literals() {
        assert_eq!(parse_float32("1.5e-3"), Some(0.0015));
        assert_eq!(parse_float32("2.0"), Some(2.0));
        assert_eq!(parse_float32("3.4028235e38"), Some(f32::MAX));
        assert_eq!(parse_float32("3.5e38"), Some(f32::INFINITY));
    }
}
