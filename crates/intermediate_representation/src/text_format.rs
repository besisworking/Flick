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

pub fn format_boolean(value: bool) -> String {
    value.to_string()
}

/// Вектор: `<1.0, 2.5, -3.0>`.
pub fn format_vector(lanes: &[f64]) -> String {
    let lanes: Vec<String> = lanes.iter().map(|lane| format_float(*lane, true)).collect();
    format!("<{}>", lanes.join(", "))
}
