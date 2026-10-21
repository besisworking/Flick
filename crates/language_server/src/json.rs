//! JSON — ровно столько, сколько нужно протоколу редактора: значения, разбор, запись.

use std::fmt::Write;

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Boolean(bool),
    Number(f64),
    Text(String),
    Array(Vec<Json>),
    /// Поля в порядке записи.
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn object(fields: Vec<(&str, Json)>) -> Json {
        Json::Object(
            fields
                .into_iter()
                .map(|(name, value)| (name.to_string(), value))
                .collect(),
        )
    }

    pub fn text(value: impl Into<String>) -> Json {
        Json::Text(value.into())
    }

    pub fn number(value: usize) -> Json {
        Json::Number(value as f64)
    }

    /// Поле объекта.
    pub fn get(&self, name: &str) -> Option<&Json> {
        match self {
            Json::Object(fields) => fields
                .iter()
                .find(|(field, _)| field == name)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// Значение по пути полей: `message.at(&["params", "textDocument", "uri"])`.
    pub fn at(&self, path: &[&str]) -> Option<&Json> {
        path.iter().try_fold(self, |value, name| value.get(name))
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Json::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_index(&self) -> Option<usize> {
        match self {
            Json::Number(number) if *number >= 0.0 && number.fract() == 0.0 => {
                Some(*number as usize)
            }
            _ => None,
        }
    }

    /// Запись в одну строку.
    pub fn render(&self) -> String {
        let mut output = String::new();
        self.render_into(&mut output);
        output
    }

    fn render_into(&self, output: &mut String) {
        match self {
            Json::Null => output.push_str("null"),
            Json::Boolean(value) => output.push_str(if *value { "true" } else { "false" }),
            Json::Number(number) => {
                if number.fract() == 0.0 && number.abs() < 1e15 {
                    let _ = write!(output, "{}", *number as i64);
                } else {
                    let _ = write!(output, "{number}");
                }
            }
            Json::Text(text) => render_text(text, output),
            Json::Array(items) => {
                output.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    item.render_into(output);
                }
                output.push(']');
            }
            Json::Object(fields) => {
                output.push('{');
                for (index, (name, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    render_text(name, output);
                    output.push(':');
                    value.render_into(output);
                }
                output.push('}');
            }
        }
    }
}

fn render_text(text: &str, output: &mut String) {
    output.push('"');
    for character in text.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            character if (character as u32) < 0x20 => {
                let _ = write!(output, "\\u{:04x}", character as u32);
            }
            character => output.push(character),
        }
    }
    output.push('"');
}

/// Разбирает JSON. Ошибка — словами, с местом.
pub fn parse(text: &str) -> Result<Json, String> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        text,
        position: 0,
    };
    let value = parser.value(0)?;
    parser.skip_spaces();
    if parser.position != parser.bytes.len() {
        return Err(format!("extra text at byte {}", parser.position));
    }
    Ok(value)
}

struct Parser<'t> {
    bytes: &'t [u8],
    text: &'t str,
    position: usize,
}

impl Parser<'_> {
    fn skip_spaces(&mut self) {
        while self
            .bytes
            .get(self.position)
            .is_some_and(|byte| matches!(byte, b' ' | b'\n' | b'\r' | b'\t'))
        {
            self.position += 1;
        }
    }

    fn expect(&mut self, word: &str) -> Result<(), String> {
        if self.text[self.position..].starts_with(word) {
            self.position += word.len();
            Ok(())
        } else {
            Err(format!("expected `{word}` at byte {}", self.position))
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > 128 {
            return Err("nested too deeply".to_string());
        }
        self.skip_spaces();
        match self.bytes.get(self.position) {
            None => Err("unexpected end".to_string()),
            Some(b'n') => self.expect("null").map(|()| Json::Null),
            Some(b't') => self.expect("true").map(|()| Json::Boolean(true)),
            Some(b'f') => self.expect("false").map(|()| Json::Boolean(false)),
            Some(b'"') => self.string().map(Json::Text),
            Some(b'[') => {
                self.position += 1;
                let mut items = Vec::new();
                self.skip_spaces();
                if self.bytes.get(self.position) == Some(&b']') {
                    self.position += 1;
                    return Ok(Json::Array(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.skip_spaces();
                    match self.bytes.get(self.position) {
                        Some(b',') => self.position += 1,
                        Some(b']') => {
                            self.position += 1;
                            return Ok(Json::Array(items));
                        }
                        _ => return Err(format!("expected `,` or `]` at byte {}", self.position)),
                    }
                }
            }
            Some(b'{') => {
                self.position += 1;
                let mut fields = Vec::new();
                self.skip_spaces();
                if self.bytes.get(self.position) == Some(&b'}') {
                    self.position += 1;
                    return Ok(Json::Object(fields));
                }
                loop {
                    self.skip_spaces();
                    let name = self.string()?;
                    self.skip_spaces();
                    self.expect(":")?;
                    let value = self.value(depth + 1)?;
                    fields.push((name, value));
                    self.skip_spaces();
                    match self.bytes.get(self.position) {
                        Some(b',') => self.position += 1,
                        Some(b'}') => {
                            self.position += 1;
                            return Ok(Json::Object(fields));
                        }
                        _ => return Err(format!("expected `,` or `}}` at byte {}", self.position)),
                    }
                }
            }
            Some(_) => self.number(),
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.position;
        while self.bytes.get(self.position).is_some_and(|byte| {
            byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E')
        }) {
            self.position += 1;
        }
        self.text[start..self.position]
            .parse::<f64>()
            .map(Json::Number)
            .map_err(|_| format!("a broken number at byte {start}"))
    }

    fn string(&mut self) -> Result<String, String> {
        if self.bytes.get(self.position) != Some(&b'"') {
            return Err(format!("expected a string at byte {}", self.position));
        }
        self.position += 1;
        let mut text = String::new();
        loop {
            let Some(character) = self.text[self.position..].chars().next() else {
                return Err("an unfinished string".to_string());
            };
            self.position += character.len_utf8();
            match character {
                '"' => return Ok(text),
                '\\' => {
                    let Some(escaped) = self.text[self.position..].chars().next() else {
                        return Err("an unfinished string".to_string());
                    };
                    self.position += 1;
                    match escaped {
                        '"' => text.push('"'),
                        '\\' => text.push('\\'),
                        '/' => text.push('/'),
                        'b' => text.push('\u{8}'),
                        'f' => text.push('\u{c}'),
                        'n' => text.push('\n'),
                        'r' => text.push('\r'),
                        't' => text.push('\t'),
                        'u' => {
                            let first = self.hex_unit()?;
                            // Суррогатная пара UTF-16: два `\u`.
                            let code = if (0xD800..0xDC00).contains(&first) {
                                self.expect("\\u")?;
                                let second = self.hex_unit()?;
                                0x10000
                                    + ((first - 0xD800) << 10)
                                    + (second.wrapping_sub(0xDC00) & 0x3FF)
                            } else {
                                first
                            };
                            text.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                        }
                        other => return Err(format!("an unknown escape `\\{other}`")),
                    }
                }
                character => text.push(character),
            }
        }
    }

    fn hex_unit(&mut self) -> Result<u32, String> {
        let digits = self
            .text
            .get(self.position..self.position + 4)
            .ok_or("an unfinished `\\u`")?;
        self.position += 4;
        u32::from_str_radix(digits, 16).map_err(|_| format!("a broken `\\u{digits}`"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_survive_a_round_trip() {
        let text = r#"{"jsonrpc":"2.0","id":7,"params":{"text":"line\n\"quoted\" é😀","list":[1,-2.5,true,null]}}"#;
        let value = parse(text).unwrap();
        assert_eq!(
            value.at(&["params", "list"]).map(|list| list.render()),
            Some("[1,-2.5,true,null]".to_string())
        );
        assert_eq!(
            value.at(&["params", "text"]).and_then(Json::as_text),
            Some("line\n\"quoted\" é😀")
        );
        assert_eq!(value.get("id").and_then(Json::as_index), Some(7));
        assert_eq!(parse(&value.render()).unwrap(), value);
        assert!(parse("{\"a\":}").is_err());
        assert!(parse("[1,2").is_err());
    }
}
