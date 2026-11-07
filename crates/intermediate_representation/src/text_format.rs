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

/// Дробное с `digits` цифрами после точки, округлённое по его точному значению (`1.005` в
/// `float32` чуть меньше 1,005 — `1.00`); без цифр — как `format_float`.
pub fn format_float_digits(value: f64, is_float32: bool, digits: Option<u8>) -> String {
    match digits {
        Some(digits) => format!("{value:.*}", usize::from(digits)),
        None => format_float(value, is_float32),
    }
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
