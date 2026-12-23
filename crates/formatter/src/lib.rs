//! `flick format`: один вид кода для всех. Форматер меняет пробелы и пустые строки, а
//! слишком длинные строки переносит внутри скобок; сами токены остаются на месте (во
//! Flick конец строки — конец команды, поэтому строки не склеиваются).
//!
//! Правила:
//! - отступ — 4 пробела на каждый уровень; уровень открывает строка, в которой осталась
//!   незакрытой скобка `{`, `(` или `[` (сколько бы их ни было в строке — один уровень);
//!   строка, которая начинается с закрывающих скобок, стоит на уровне открывшей их строки;
//! - вокруг `=`, `==`, `!=`, `<=`, `>=`, `=>`, `&&`, `||`, `^` — по пробелу; после `,` и `:`
//!   — пробел, перед ними — нет; внутри `( )` и `[ ]`, вокруг `.` и `..` — без пробелов;
//!   после `if`, `while`, `for`, `match` перед `(` — пробел, после имени (вызов,
//!   `values[0]`) — нет; перед комментарием в конце строки — один пробел;
//! - между остальными токенами пробел остаётся, если он был (несколько — один): `-x` и
//!   `a - b`, `Array<T>` и `a < b` форматер не различает и не трогает;
//! - пустых строк подряд — не больше одной; после `{` в конце строки и перед строкой,
//!   которая начинается с `}`, — ни одной; в конце файла — ровно один перевод строки;
//! - строка длиннее `LINE_WIDTH` знаков с отступом переносится по списку в скобках
//!   (аргументы, параметры, поля литерала): по одному элементу на строке, внутри скобок
//!   переводы строк ничего не значат. Склеивать строки форматер не будет.
//!
//! Перед ответом форматер проверяет себя: дерево программы до и после одинаковое.

use lexer::{Keyword, Token, TokenKind};
use source_files::{SourceFile, Span};
use syntax_tree::render_tree;

/// Отформатированный текст файла. Ошибка — если в файле есть ошибки разбора (такой файл
/// форматер не трогает) или если форматирование изменило бы смысл (ошибка форматера).
pub fn format_source(name: &str, text: &str) -> Result<String, String> {
    let source_file = SourceFile::new(name, text);
    let parsed = parser::parse(&source_file);
    if diagnostics::has_errors(&parsed.diagnostics) {
        return Err(format!(
            "`{name}` has syntax errors; fix them first (`flick check`)"
        ));
    }
    let lexed = lexer::tokenize(&source_file);
    let tokens = whole_templates(&lexed.tokens);
    let formatted = format_tokens(source_file.text(), &tokens);

    let formatted_file = SourceFile::new(name, formatted.as_str());
    let reparsed = parser::parse(&formatted_file);
    if diagnostics::has_errors(&reparsed.diagnostics)
        || render_tree(&reparsed.tree) != render_tree(&parsed.tree)
    {
        return Err(format!(
            "formatting would change the meaning of `{name}` (a formatter bug); the file is left as it is"
        ));
    }
    Ok(formatted)
}

/// Текст со значениями (`$"Счёт: {score}"`) — один токен, как обычный текст: внутри него
/// ничего не переносится и не меняется.
fn whole_templates(tokens: &[Token]) -> Vec<Token> {
    let mut merged = Vec::with_capacity(tokens.len());
    let mut open = 0;
    let mut start = 0;
    for token in tokens {
        match token.kind {
            TokenKind::TextTemplateStart => {
                if open == 0 {
                    start = token.span.start;
                }
                open += 1;
            }
            TokenKind::TextTemplateEnd if open > 0 => {
                open -= 1;
                if open == 0 {
                    merged.push(Token::new(
                        TokenKind::StringLiteral,
                        Span::new(start, token.span.end),
                    ));
                }
            }
            _ if open > 0 => {}
            _ => merged.push(*token),
        }
    }
    merged
}

/// Строка исходного текста: её токены (без перевода строки) и сколько пустых строк
/// было после неё.
struct Line {
    tokens: Vec<Token>,
    blank_lines_after: usize,
}

fn split_into_lines(text: &str, tokens: &[Token]) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut current = Vec::new();
    for token in tokens {
        match token.kind {
            TokenKind::Newline => {
                let breaks = text[token.span.start..token.span.end]
                    .bytes()
                    .filter(|byte| *byte == b'\n')
                    .count();
                lines.push(Line {
                    tokens: std::mem::take(&mut current),
                    blank_lines_after: breaks.saturating_sub(1),
                });
            }
            TokenKind::EndOfFile => {}
            _ => current.push(*token),
        }
    }
    if !current.is_empty() {
        lines.push(Line {
            tokens: current,
            blank_lines_after: 0,
        });
    }
    lines
}

/// Самая длинная строка (с отступом), которую форматер оставляет как есть.
pub const LINE_WIDTH: usize = 100;

/// Строка, слишком длинная для `LINE_WIDTH`, — несколько строк: самый длинный список в
/// скобках — по элементу на строке. Ответ: строки с уровнями отступа.
fn wrap_line(text: &str, tokens: &[Token], depth: usize) -> Vec<(usize, Vec<Token>)> {
    if fits(text, tokens, depth) {
        return vec![(depth, tokens.to_vec())];
    }
    // Формула вне скобок — по её самому слабому знаку; иначе — список в скобках.
    if let Some(lines) = formula_lines(text, tokens, depth, depth + 1) {
        return lines;
    }
    let Some((open, close)) = widest_list(tokens) else {
        return vec![(depth, tokens.to_vec())];
    };
    let mut lines = wrap_line(text, &tokens[..=open], depth);
    let mut item = Vec::new();
    let mut groups = Groups::default();
    for (index, token) in tokens[open + 1..close].iter().enumerate() {
        groups.step(tokens, open + 1 + index);
        item.push(*token);
        if token.kind == TokenKind::Comma && groups.depth() == 0 {
            lines.extend(wrap_line(text, &std::mem::take(&mut item), depth + 1));
        }
    }
    if !item.is_empty() {
        lines.extend(wrap_line(text, &item, depth + 1));
    }
    lines.extend(wrap_line(text, &tokens[close..], depth));
    lines
}

fn fits(text: &str, tokens: &[Token], depth: usize) -> bool {
    depth * 4 + render_line(text, tokens).chars().count() <= LINE_WIDTH
}

/// Формула, разбитая после знаков: первая часть на `depth`, остальные — на
/// `continuation` (все продолжения на одном уровне, как их видит второй проход).
/// `None`, если так строки не уложить в ширину — тогда формулу лучше не трогать.
fn formula_lines(
    text: &str,
    tokens: &[Token],
    depth: usize,
    continuation: usize,
) -> Option<Vec<(usize, Vec<Token>)>> {
    let breaks = formula_breaks(tokens)?;
    let mut lines = Vec::new();
    let mut start = 0;
    let ends = breaks
        .iter()
        .map(|position| position + 1)
        .chain(std::iter::once(tokens.len()));
    for (number, end) in ends.enumerate() {
        let part = &tokens[start..end];
        let part_depth = if number == 0 { depth } else { continuation };
        if fits(text, part, part_depth) {
            lines.push((part_depth, part.to_vec()));
        } else if number == 0 && depth != continuation {
            // Начало команды переносится по обычным правилам (например, список в скобках).
            lines.extend(wrap_line(text, part, depth));
        } else {
            lines.extend(formula_lines(text, part, part_depth, continuation)?);
        }
        start = end;
    }
    Some(lines)
}

/// Знак, которым может кончаться строка, если команда продолжается на следующей.
/// `<` и `>` сюда не входят: ими кончаются и типы (`type Numbers = Array<int32>`).
fn continues_command(kind: TokenKind) -> bool {
    use TokenKind as K;
    matches!(
        kind,
        K::Plus
            | K::Minus
            | K::Asterisk
            | K::Slash
            | K::Percent
            | K::EqualTo
            | K::NotEqualTo
            | K::LessThanOrEqualTo
            | K::GreaterThanOrEqualTo
            | K::LogicalAnd
            | K::LogicalOr
            | K::BitwiseAnd
            | K::BitwiseOr
            | K::BitwiseXor
            | K::ShiftLeft
            | K::Dot
            | K::FatArrow
    )
}

/// Места переноса формулы: знаки самого слабого уровня вне скобок (`||`, затем `&&`,
/// затем `+` и `-`, затем `*`, `/`, `%`), после которых строка продолжается. Условие
/// `if (…)` / `while (…)` целиком в скобках — его знаки внутри них. `None` — если таких
/// знаков нет.
fn formula_breaks(tokens: &[Token]) -> Option<Vec<usize>> {
    breaks_at_depth(tokens, 0).or_else(|| {
        use TokenKind as K;
        let start = usize::from(tokens.first()?.kind == K::Keyword(Keyword::Else));
        if !matches!(
            tokens.get(start)?.kind,
            K::Keyword(Keyword::If | Keyword::While)
        ) || tokens.get(start + 1)?.kind != K::LeftParenthesis
        {
            return None;
        }
        // Скобка условия закрывается последним токеном строки.
        let mut groups = Groups::default();
        for position in start + 1..tokens.len() {
            groups.step(tokens, position);
            if groups.depth() == 0 && position != tokens.len() - 1 {
                return None;
            }
        }
        breaks_at_depth(tokens, 1)
    })
}

/// Знаки самого слабого уровня на глубине скобок `target`.
fn breaks_at_depth(tokens: &[Token], target: usize) -> Option<Vec<usize>> {
    use TokenKind as K;
    let levels: [&[K]; 4] = [
        &[K::LogicalOr],
        &[K::LogicalAnd],
        &[K::Plus, K::Minus],
        &[K::Asterisk, K::Slash, K::Percent],
    ];
    for level in levels {
        let mut groups = Groups::default();
        let mut breaks = Vec::new();
        for position in 0..tokens.len() {
            let kind = tokens[position].kind;
            if groups.step(tokens, position) {
                continue;
            }
            if groups.depth() == target
                && level.contains(&kind)
                && position + 1 < tokens.len()
                && !is_comment(tokens[position + 1].kind)
                // Знак между значениями (не `-x`): слева значение.
                && position > 0
                && matches!(
                    tokens[position - 1].kind,
                    K::Identifier
                        | K::IntegerLiteral
                        | K::FloatLiteral
                        | K::StringLiteral
                        | K::RightParenthesis
                        | K::RightBracket
                        | K::RightBrace
                        | K::Keyword(Keyword::True | Keyword::False | Keyword::This)
                )
            {
                breaks.push(position);
            }
        }
        if !breaks.is_empty() {
            return Some(breaks);
        }
    }
    None
}

/// Скобки строки со списком через запятую, закрытые в этой же строке (самый длинный
/// список).
fn widest_list(tokens: &[Token]) -> Option<(usize, usize)> {
    let mut stack: Vec<(usize, bool)> = Vec::new();
    let mut found: Option<(usize, usize)> = None;
    for position in 0..tokens.len() {
        let kind = tokens[position].kind;
        if is_opening(kind) || opens_angle(tokens, position) {
            stack.push((position, false));
        } else if is_closing(kind)
            || (closes_angle(tokens, position)
                && stack
                    .last()
                    .is_some_and(|(open, _)| tokens[*open].kind == TokenKind::LessThan))
        {
            // Самый длинный список: внешний длиннее вложенных, из соседних — тот, где
            // больше текста (`Make(1, 2).Apply(Pair{...})` переносит литерал).
            if let Some((open, has_comma)) = stack.pop()
                && has_comma
                && is_opening(tokens[open].kind)
                && found.is_none_or(|(first, last)| position - open > last - first)
            {
                found = Some((open, position));
            }
        } else if kind == TokenKind::Comma
            && let Some(top) = stack.last_mut()
        {
            top.1 = true;
        }
    }
    found
}

/// Открывает вложенную группу: скобку или `<` типа (`Result<A, B>`: без пробела перед `<`).
fn opens_group(tokens: &[Token], position: usize) -> bool {
    is_opening(tokens[position].kind) || opens_angle(tokens, position)
}

/// Открытые группы строки: у каждой — угловая ли она (`<…>` типа). `>` закрывает группу,
/// только если внутренняя открытая — угловая: сдвиг `a >> 4` лексер даёт двумя `>`.
#[derive(Default)]
struct Groups {
    angles: Vec<bool>,
}

impl Groups {
    /// Учитывает токен; ответ — открыл или закрыл ли он группу.
    fn step(&mut self, tokens: &[Token], position: usize) -> bool {
        if opens_group(tokens, position) {
            self.angles
                .push(tokens[position].kind == TokenKind::LessThan);
            true
        } else if is_closing(tokens[position].kind)
            || (closes_angle(tokens, position) && self.angles.last() == Some(&true))
        {
            self.angles.pop();
            true
        } else {
            false
        }
    }

    fn depth(&self) -> usize {
        self.angles.len()
    }
}

fn opens_angle(tokens: &[Token], position: usize) -> bool {
    tokens[position].kind == TokenKind::LessThan
        && position > 0
        && tokens[position - 1].kind == TokenKind::Identifier
        && tokens[position - 1].span.end == tokens[position].span.start
}

fn closes_angle(tokens: &[Token], position: usize) -> bool {
    tokens[position].kind == TokenKind::GreaterThan
        && position > 0
        && tokens[position - 1].span.end == tokens[position].span.start
}

fn is_opening(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::LeftBrace | TokenKind::LeftParenthesis | TokenKind::LeftBracket
    )
}

fn is_closing(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::RightBrace | TokenKind::RightParenthesis | TokenKind::RightBracket
    )
}

fn format_tokens(text: &str, tokens: &[Token]) -> String {
    let lines = split_into_lines(text, tokens);
    // Уровни отступа: у каждого — сколько его скобок ещё не закрыто.
    let mut levels: Vec<usize> = Vec::new();
    let mut output = String::new();
    let mut pending_blank_lines = 0;
    let mut previous_opens_block = true; // начало файла: пустые строки не нужны
    let mut previous_continues = false;
    // Отступ строки, с которой началась команда-продолжение: все её продолжения — на шаг
    // глубже, но не мельче скобок, внутри которых стоят.
    let mut chain_start: Option<usize> = None;
    for line in &lines {
        if line.tokens.is_empty() {
            continue;
        }
        let starts_with_closing = is_closing(line.tokens[0].kind);
        // Ведущие закрывающие скобки закрывают уровни до того, как строка получит отступ.
        let levels_before = levels.len();
        let mut position = 0;
        while position < line.tokens.len() && is_closing(line.tokens[position].kind) {
            close_bracket(&mut levels);
            position += 1;
        }
        // Строка открыла несколько скобок сразу (`Expect(Distance(Ray{`) — один уровень; строка,
        // которая начинает их закрывать (`}.HitBox(box)) < 0.0)`), стоит на его начале, хотя
        // остальные скобки уровня закроются дальше в ней же.
        let partly_closed = starts_with_closing && levels.len() == levels_before && position > 0;
        // Продолжение команды (прошлая строка кончилась знаком операции) — на шаг глубже.
        // Блок `{ … }` после `=>` стоит на уровне своей ветки.
        let starts_block = line.tokens.first().is_some_and(|token| {
            matches!(token.kind, TokenKind::LeftBrace | TokenKind::RightBrace)
        });
        let base = levels.len() - usize::from(partly_closed && !levels.is_empty());
        let depth = match chain_start {
            Some(start) if previous_continues && !starts_block => base.max(start + 1),
            _ => base,
        };
        let mut opened_here = false;
        for token in &line.tokens[position..] {
            if is_opening(token.kind) {
                if opened_here {
                    if let Some(top) = levels.last_mut() {
                        *top += 1;
                    }
                } else {
                    levels.push(1);
                    opened_here = true;
                }
            } else if is_closing(token.kind) {
                close_bracket(&mut levels);
                if levels.len() < depth + usize::from(opened_here) {
                    opened_here = false;
                }
            }
        }

        if pending_blank_lines > 0 && !previous_opens_block && !starts_with_closing {
            output.push('\n');
        }
        for (line_depth, tokens) in wrap_line(text, &line.tokens, depth) {
            for _ in 0..line_depth {
                output.push_str("    ");
            }
            output.push_str(&render_line(text, &tokens));
            output.push('\n');
        }
        pending_blank_lines = line.blank_lines_after;
        let continues = line
            .tokens
            .iter()
            .rev()
            .find(|token| !is_comment(token.kind))
            .is_some_and(|token| continues_command(token.kind));
        chain_start = match (continues, previous_continues) {
            (false, _) => None,
            (true, true) => chain_start.or(Some(depth)),
            (true, false) => Some(depth),
        };
        previous_continues = continues;
        previous_opens_block = line
            .tokens
            .iter()
            .rev()
            .find(|token| !is_comment(token.kind))
            .is_some_and(|token| token.kind == TokenKind::LeftBrace);
    }
    output
}

fn close_bracket(levels: &mut Vec<usize>) {
    if let Some(top) = levels.last_mut() {
        *top = top.saturating_sub(1);
        if *top == 0 {
            levels.pop();
        }
    }
}

fn is_comment(kind: TokenKind) -> bool {
    matches!(kind, TokenKind::Comment | TokenKind::DocumentationComment)
}

/// Токены знаков составного присваивания (`+=`, `>>=`): знак операции и вплотную
/// следующий `=` (у `>>=` — `>` и `>=` или `>`, `>`, `=`). Внутри знака пробелов нет,
/// перед знаком — один пробел.
fn compound_assignment_parts(tokens: &[Token]) -> Vec<bool> {
    use TokenKind as K;
    let mut parts = vec![false; tokens.len()];
    let adjacent =
        |first: usize, second: usize| tokens[first].span.end == tokens[second].span.start;
    for index in 0..tokens.len() {
        let is_sign = matches!(
            tokens[index].kind,
            K::Plus
                | K::Minus
                | K::Asterisk
                | K::Slash
                | K::Percent
                | K::BitwiseAnd
                | K::BitwiseOr
                | K::BitwiseXor
                | K::ShiftLeft
        );
        if is_sign
            && index + 1 < tokens.len()
            && tokens[index + 1].kind == K::Assign
            && adjacent(index, index + 1)
        {
            parts[index] = true;
            parts[index + 1] = true;
        }
        if tokens[index].kind == K::GreaterThan && index + 1 < tokens.len() {
            if tokens[index + 1].kind == K::GreaterThanOrEqualTo && adjacent(index, index + 1) {
                parts[index] = true;
                parts[index + 1] = true;
            } else if tokens[index + 1].kind == K::GreaterThan
                && index + 2 < tokens.len()
                && tokens[index + 2].kind == K::Assign
                && adjacent(index, index + 1)
                && adjacent(index + 1, index + 2)
            {
                parts[index] = true;
                parts[index + 1] = true;
                parts[index + 2] = true;
            }
        }
    }
    parts
}

/// Двоеточия тернарника (`условие ? a : b`): перед ними нужен пробел, в отличие
/// от именованного аргумента (`F(x: 1)`). Двоеточие тернарника — на той же глубине
/// скобок, что и ближайший незакрытый `?`.
fn conditional_colons(tokens: &[Token]) -> Vec<bool> {
    let mut colons = vec![false; tokens.len()];
    let mut depth = 0usize;
    let mut questions: Vec<usize> = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        match token.kind {
            TokenKind::LeftParenthesis | TokenKind::LeftBracket => depth += 1,
            TokenKind::RightParenthesis | TokenKind::RightBracket => {
                depth = depth.saturating_sub(1);
                while questions.last().is_some_and(|&at| at > depth) {
                    questions.pop();
                }
            }
            TokenKind::Question => questions.push(depth),
            TokenKind::Colon if questions.last() == Some(&depth) => {
                colons[index] = true;
                questions.pop();
            }
            _ => {}
        }
    }
    colons
}

fn render_line(text: &str, tokens: &[Token]) -> String {
    let compound = compound_assignment_parts(tokens);
    let conditional_colon = conditional_colons(tokens);
    let mut rendered = String::new();
    for (index, token) in tokens.iter().enumerate() {
        if index > 0 {
            let previous = tokens[index - 1];
            let had_space = previous.span.end < token.span.start;
            let space = if compound[index] {
                // Пробел перед знаком составного присваивания, внутри знака — нет.
                !compound[index - 1]
            } else if conditional_colon[index] {
                true
            } else {
                needs_space(previous.kind, token.kind, had_space)
            };
            if space {
                rendered.push(' ');
            }
        }
        rendered.push_str(&text[token.span.start..token.span.end]);
    }
    rendered
}

/// Нужен ли пробел между соседними токенами одной строки.
fn needs_space(left: TokenKind, right: TokenKind, had_space: bool) -> bool {
    use TokenKind as K;
    if is_comment(right) {
        return true;
    }
    // Без пробела: перед `,` `:` `)` `]` `.` `..`, после `(` `[` `.` `..`.
    if matches!(
        right,
        K::Comma | K::Colon | K::RightParenthesis | K::RightBracket | K::Dot | K::DotDot
    ) || matches!(
        left,
        K::LeftParenthesis | K::LeftBracket | K::Dot | K::DotDot
    ) {
        return false;
    }
    if matches!(left, K::Comma | K::Colon) {
        return true;
    }
    let spaced = |kind: TokenKind| {
        matches!(
            kind,
            K::Assign
                | K::EqualTo
                | K::NotEqualTo
                | K::LessThanOrEqualTo
                | K::GreaterThanOrEqualTo
                | K::FatArrow
                | K::LogicalAnd
                | K::LogicalOr
                | K::BitwiseXor
                | K::Question
        )
    };
    if spaced(left) || spaced(right) {
        return true;
    }
    // Вызов и обращение по номеру: `Sum(a)`, `values[0]`, `Make()(...)`.
    if matches!(right, K::LeftParenthesis | K::LeftBracket)
        && matches!(left, K::Identifier | K::RightParenthesis | K::RightBracket)
    {
        return false;
    }
    if right == K::LeftParenthesis
        && matches!(
            left,
            K::Keyword(Keyword::If | Keyword::While | Keyword::For | Keyword::Match)
        )
    {
        return true;
    }
    // `kernel(64) function`, `fragment(blend: alpha) realtime function`.
    if left == K::RightParenthesis && matches!(right, K::Keyword(_)) {
        return true;
    }
    had_space
}

#[cfg(test)]
mod tests {
    use super::format_source;

    fn format(lines: &[&str]) -> String {
        format_source("test.flick", &lines.join("\n")).expect("форматируется")
    }

    #[test]
    fn conditional_expression_gets_spaces() {
        assert_eq!(
            format(&[
                "module game",
                "",
                "function int32 F(boolean flag)",
                "{",
                "    return flag?1:2",
                "}",
            ]),
            [
                "module game",
                "",
                "function int32 F(boolean flag)",
                "{",
                "    return flag ? 1 : 2",
                "}",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn compound_assignment_signs_stay_whole() {
        assert_eq!(
            format(&[
                "module game",
                "",
                "function void F()",
                "{",
                "    var x=1",
                "    x+=2",
                "    x   <<=  3",
                "    x>>=1",
                "    x &= 12",
                "}",
            ]),
            [
                "module game",
                "",
                "function void F()",
                "{",
                "    var x = 1",
                "    x += 2",
                "    x <<= 3",
                "    x >>= 1",
                "    x &= 12",
                "}",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn indentation_and_spaces_become_uniform() {
        assert_eq!(
            format(&[
                "module   game",
                "",
                "",
                "",
                "function int32 Sum( Array<int32>  values ,int32 start)",
                "{",
                "",
                "  mutable int32 total=start   // начало",
                "\tfor(let value in values [ 0 .. 2 ])",
                "        {",
                "    total = total+value",
                "            }",
                "",
                "    return total",
                "",
                "}",
            ]),
            [
                "module game",
                "",
                "function int32 Sum(Array<int32> values, int32 start)",
                "{",
                "    mutable int32 total = start // начало",
                "    for (let value in values[0..2])",
                "    {",
                "        total = total+value",
                "    }",
                "",
                "    return total",
                "}",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn a_line_opening_several_brackets_indents_once() {
        assert_eq!(
            format(&[
                "module game",
                "struct Pair",
                "{",
                "    int32 first",
                "    int32 second",
                "}",
                "function Pair Make()",
                "{",
                "return Pair{",
                "first: 1,",
                "second: Add(2,",
                "3)",
                "}",
                "}",
                "function int32 Add(int32 a, int32 b)",
                "{",
                "    return a + b",
                "}",
            ]),
            [
                "module game",
                "struct Pair",
                "{",
                "    int32 first",
                "    int32 second",
                "}",
                "function Pair Make()",
                "{",
                "    return Pair{",
                "        first: 1,",
                "        second: Add(2,",
                "            3)",
                "    }",
                "}",
                "function int32 Add(int32 a, int32 b)",
                "{",
                "    return a + b",
                "}",
                "",
            ]
            .join("\n")
        );
    }

    /// Вся библиотека и все примеры уже в одном виде: форматер их не меняет.
    #[test]
    fn library_and_examples_are_formatted() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let mut folders = vec![
            std::path::PathBuf::from(root).join("library"),
            std::path::PathBuf::from(root).join("examples"),
            std::path::PathBuf::from(root).join("compiler"),
        ];
        let mut checked = 0;
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).expect("папка читается") {
                let path = entry.expect("запись папки").path();
                if path.is_dir() {
                    folders.push(path);
                } else if path
                    .extension()
                    .is_some_and(|extension| extension == "flick")
                {
                    let text = std::fs::read_to_string(&path).expect("файл читается");
                    let name = path.display().to_string();
                    assert_eq!(
                        format_source(&name, &text).expect("форматируется"),
                        text,
                        "`{name}` is not formatted: run `flick format`"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 20, "{checked}");
    }

    #[test]
    fn long_formulas_are_wrapped_after_the_weakest_operator() {
        let source = [
            "module game",
            "function bool IsVisible(int32 positionX, int32 positionY, int32 screenWidth, int32 screenHeight)",
            "{",
            "    let total = positionX * screenWidth + positionY * screenHeight + positionX * positionY - screenWidth",
            "    return positionX >= 0 && positionY >= 0 && positionX < screenWidth && positionY < screenHeight && total != 0",
            "}",
        ];
        let once = format(&source);
        assert_eq!(
            once,
            [
                "module game",
                "function bool IsVisible(int32 positionX, int32 positionY, int32 screenWidth, int32 screenHeight)",
                "{",
                "    let total = positionX * screenWidth +",
                "        positionY * screenHeight +",
                "        positionX * positionY -",
                "        screenWidth",
                "    return positionX >= 0 &&",
                "        positionY >= 0 &&",
                "        positionX < screenWidth &&",
                "        positionY < screenHeight &&",
                "        total != 0",
                "}",
                "",
            ]
            .join("\n")
        );
        let lines: Vec<&str> = once.lines().collect();
        assert_eq!(format(&lines), once, "второй проход ничего не меняет");

        // Если части всё равно не помещаются, формулу не трогаем: лесенка хуже длинной строки.
        let nested = [
            "module game",
            "function float32 Series(float32 square)",
            "{",
            "    return 1.0 - square * (1.0 / 3.0 - square * (1.0 / 5.0 - square * (1.0 / 7.0 - square * (1.0 / 9.0 - square * (1.0 / 11.0 - square)))))",
            "}",
        ];
        assert_eq!(format(&nested), nested.join("\n") + "\n");
    }

    #[test]
    fn a_line_closing_part_of_its_brackets_stays_at_their_start() {
        let source = [
            "module game",
            "function boolean Far(Box box)",
            "{",
            "    return Distance(Ray{origin: Point(-5.0, 2.0, 0.5), direction: Point(1.0, 0.0, 0.0)}.HitBox(box)) < 0.0",
            "}",
        ];
        let once = format(&source);
        assert!(once.contains("\n    }.HitBox(box)) < 0.0\n"), "{once}");
        let lines: Vec<&str> = once.lines().collect();
        assert_eq!(format(&lines), once, "второй проход ничего не меняет");
    }

    #[test]
    fn long_conditions_wrap_inside_their_parentheses() {
        let source = [
            "module game",
            "function boolean F(uint8 method, uint8 flags)",
            "{",
            "    if (method & 15 != 8 || method >> 4 > 7 || (uint32.From(method) * 256 + uint32.From(flags)) % 31 != 0 || flags & 32 != 0)",
            "    {",
            "        return false",
            "    }",
            "    return true",
            "}",
        ];
        let once = format(&source);
        // Сдвиг `>>` — не конец угловой скобки; продолжения — на одном уровне.
        assert!(
            once.contains(
                "    if (method & 15 != 8 ||\n        method >> 4 > 7 ||\n        (uint32.From(method) * 256 + uint32.From(flags)) % 31 != 0 ||\n        flags & 32 != 0)\n"
            ),
            "{once}"
        );
        let lines: Vec<&str> = once.lines().collect();
        assert_eq!(format(&lines), once, "второй проход ничего не меняет");
    }

    #[test]
    fn long_lines_are_wrapped_inside_brackets() {
        let source = [
            "module game",
            "struct Pair",
            "{",
            "    int32 first",
            "    int32 second",
            "}",
            "function Result<Pair, int32> MakeFromManyValues(int32 firstValue, int32 secondValue, int32 thirdValue)",
            "{",
            "    let pair = Combine(Pair{first: firstValue + secondValue + thirdValue, second: secondValue}, 1, 2)",
            "    return ok(pair)",
            "}",
            "function Pair Combine(Pair pair, int32 extraFirstValue, int32 extraSecondValue)",
            "{",
            "    return Pair{first: pair.first + extraFirstValue, second: pair.second + extraSecondValue}",
            "}",
        ];
        let once = format(&source);
        assert_eq!(
            once,
            [
                "module game",
                "struct Pair",
                "{",
                "    int32 first",
                "    int32 second",
                "}",
                "function Result<Pair, int32> MakeFromManyValues(",
                "    int32 firstValue,",
                "    int32 secondValue,",
                "    int32 thirdValue",
                ")",
                "{",
                "    let pair = Combine(",
                "        Pair{first: firstValue + secondValue + thirdValue, second: secondValue},",
                "        1,",
                "        2",
                "    )",
                "    return ok(pair)",
                "}",
                "function Pair Combine(Pair pair, int32 extraFirstValue, int32 extraSecondValue)",
                "{",
                "    return Pair{first: pair.first + extraFirstValue, second: pair.second + extraSecondValue}",
                "}",
                "",
            ]
            .join("\n")
        );
        assert!(
            once.lines()
                .all(|line| line.chars().count() <= super::LINE_WIDTH)
        );
        assert_eq!(format_source("again.flick", &once).unwrap(), once);
    }

    #[test]
    fn files_with_syntax_errors_are_left_alone() {
        assert!(format_source("broken.flick", "module game\nfunction (").is_err());
    }

    #[test]
    fn formatting_twice_changes_nothing() {
        let once = format(&[
            "module game",
            "/// Описание.",
            "function boolean Check(int32 a , int32 b)",
            "{",
            "    // Комментарий на своей строке.",
            "    return a>=b&&a!=0 // и в конце",
            "}",
        ]);
        assert_eq!(format_source("again.flick", &once).unwrap(), once);
    }
}
