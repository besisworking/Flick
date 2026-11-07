//! Как значения выглядят на экране (`Console.Print`). Одно место для интерпретатора и
//! среды выполнения машинного кода: вывод совпадает символ в символ.

/// Целое: обычная десятичная запись (`-42`).
pub fn format_integer(value: i128) -> String {
    value.to_string()
}

/// Дробное: кратчайшая запись, которая читается обратно в то же число. У `float32` —
/// по точности `float32` (`0.1`, а не `0.10000000149011612`). Целые значения — с `.0`,
/// чтобы дробное число не путалось с целым; NaN и бесконечности — `NaN`, `inf`, `-inf`.
pub fn format_float(value: f64, is_float32: bool) -> String {
    if is_float32 {
        format!("{:?}", value as f32)
    } else {
        format!("{value:?}")
    }
}

/// Дробное с `digits` цифрами после точки, как привычно человеку: по точному значению
/// числа, половина — от нуля (`2.5:0` → `3`, `4.25:1` → `4.3`; `1.005` в `float32` чуть
/// меньше 1,005 — `1.00`). Ноль после округления — без минуса. Без цифр — как
/// `format_float`.
pub fn format_float_digits(value: f64, is_float32: bool, digits: Option<u8>) -> String {
    let Some(digits) = digits else {
        return format_float(value, is_float32);
    };
    if !value.is_finite() {
        return format_float(value, is_float32);
    }
    let digits = usize::from(digits);
    // Точные цифры с запасом: округление на 25-й лишней цифре не дойдёт до нужных, если за
    // нужной цифрой не одни девятки (тогда — все цифры, `f64` кончается раньше 1100-й).
    let mut written = format!("{:.*}", digits + 25, value.abs());
    if written.ends_with(&"0".repeat(24)) {
        written = format!("{:.*}", 1100, value.abs());
    }
    let (whole, fraction) = written.split_once('.').unwrap_or((&written, ""));
    let mut kept: Vec<u8> = whole.bytes().chain(fraction.bytes().take(digits)).collect();
    if fraction
        .as_bytes()
        .get(digits)
        .is_some_and(|next| *next >= b'5')
    {
        // Прибавить единицу последнего разряда.
        let mut position = kept.len();
        loop {
            if position == 0 {
                kept.insert(0, b'1');
                break;
            }
            position -= 1;
            if kept[position] == b'9' {
                kept[position] = b'0';
            } else {
                kept[position] += 1;
                break;
            }
        }
    }
    let whole_count = kept.len() - digits;
    let mut shown = String::new();
    if value.is_sign_negative() && kept.iter().any(|digit| *digit != b'0') {
        shown.push('-');
    }
    shown.push_str(std::str::from_utf8(&kept[..whole_count]).unwrap_or("0"));
    if digits > 0 {
        shown.push('.');
        shown.push_str(std::str::from_utf8(&kept[whole_count..]).unwrap_or(""));
    }
    shown
}

/// Вектор с `digits` цифрами после точки у каждого числа.
pub fn format_vector_digits(lanes: &[f64], digits: Option<u8>) -> String {
    let lanes: Vec<String> = lanes
        .iter()
        .map(|lane| format_float_digits(*lane, true, digits))
        .collect();
    format!("<{}>", lanes.join(", "))
}

pub fn format_boolean(value: bool) -> String {
    value.to_string()
}

/// Вектор: `<1.0, 2.5, -3.0>`.
pub fn format_vector(lanes: &[f64]) -> String {
    let lanes: Vec<String> = lanes.iter().map(|lane| format_float(*lane, true)).collect();
    format!("<{}>", lanes.join(", "))
}

/// Число из текста (`int32.Parse`). Целое — десятичное, со знаком `-` или `+` или без
/// него, без пробелов; не помещается в тип — `None`. Дробное — как в коде (`2.5`, `-1e3`,
/// `inf`, `NaN`); `float32` читается сразу с точностью `float32`.
pub fn parse_number(text: &str, target: &crate::IrType) -> Option<crate::arithmetic::Number> {
    use crate::arithmetic::Number;
    match target {
        crate::IrType::Integer(integer) => {
            let value: i128 = text.parse().ok()?;
            integer.contains(value).then_some(Number::Integer(value))
        }
        crate::IrType::Float32 => text
            .parse::<f32>()
            .ok()
            .map(|value| Number::Float(f64::from(value))),
        crate::IrType::Float64 => text.parse::<f64>().ok().map(Number::Float),
        _ => None,
    }
}

/// Отпечаток байтов текста: FNV-1a, 64 бита. Одна функция для интерпретатора и машинного
/// кода, поэтому `Hash.Of(text)` совпадает до бита.
pub fn text_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod digit_tests {
    use super::format_float_digits;

    #[test]
    fn fractions_round_half_away_from_zero_by_their_exact_value() {
        let cases: [(f64, bool, u8, &str); 14] = [
            (4.25, true, 1, "4.3"),
            (2.5, false, 0, "3"),
            (-2.5, false, 0, "-3"),
            (1.005, true, 2, "1.00"),
            (0.125, false, 2, "0.13"),
            (9.995, false, 2, "9.99"),
            (9.999, false, 2, "10.00"),
            (99.96, false, 1, "100.0"),
            (-0.001, false, 2, "0.00"),
            (0.0, false, 3, "0.000"),
            (1.23456, false, 4, "1.2346"),
            (1e21, false, 1, "1000000000000000000000.0"),
            (0.45, false, 1, "0.5"),
            (f64::INFINITY, false, 2, "inf"),
        ];
        for (value, is_float32, digits, expected) in cases {
            let value = if is_float32 {
                f64::from(value as f32)
            } else {
                value
            };
            assert_eq!(
                format_float_digits(value, is_float32, Some(digits)),
                expected,
                "{value}"
            );
        }
    }
}
