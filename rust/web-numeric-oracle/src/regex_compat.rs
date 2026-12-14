use crate::py::{Exc, R};
use regex::Regex;

const UNSUPPORTED: Exc = Exc::Unsupported("regex");

pub struct PyRegex {
    regex: Regex,
    greedy_only: bool,
    class_escapes: bool,
}

enum Piece {
    Text(String),
    Group(usize),
}

fn scan_counted(chars: &[char], start: usize) -> R<usize> {
    let mut index = start + 1;
    let mut digits = 0;
    while index < chars.len() && chars[index].is_ascii_digit() {
        index += 1;
        digits += 1;
    }
    if digits == 0 {
        return Err(UNSUPPORTED);
    }
    if index < chars.len() && chars[index] == ',' {
        index += 1;
        while index < chars.len() && chars[index].is_ascii_digit() {
            index += 1;
        }
    }
    if index < chars.len() && chars[index] == '}' {
        Ok(index)
    } else {
        Err(UNSUPPORTED)
    }
}

fn scan_escape(chars: &[char], index: usize, in_class: bool, class_escapes: &mut bool) -> R<usize> {
    let Some(&next) = chars.get(index + 1) else {
        return Err(UNSUPPORTED);
    };
    match next {
        'd' | 'D' | 'w' | 'W' | 's' | 'S' => *class_escapes = true,
        'b' | 'B' if !in_class => *class_escapes = true,
        'n' | 't' | 'r' | 'f' | 'v' => {}
        'x' => {
            let hex = chars.get(index + 2..index + 4).ok_or(UNSUPPORTED)?;
            if !hex.iter().all(char::is_ascii_hexdigit) {
                return Err(UNSUPPORTED);
            }
            return Ok(index + 3);
        }
        '<' | '>' => return Err(UNSUPPORTED),
        other if other.is_ascii_alphanumeric() => return Err(UNSUPPORTED),
        _ => {}
    }
    Ok(index + 1)
}

pub fn compile(pattern: &str) -> R<PyRegex> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut greedy_only = true;
    let mut class_escapes = false;
    let mut in_class = false;
    let mut class_start = 0;
    let mut previous_quantifier = false;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' {
            index = scan_escape(&chars, index, in_class, &mut class_escapes)? + 1;
            previous_quantifier = false;
            continue;
        }
        if in_class {
            if ch == '[' {
                return Err(UNSUPPORTED);
            }
            if matches!(ch, '&' | '-' | '~') && chars.get(index + 1) == Some(&ch) {
                return Err(UNSUPPORTED);
            }
            if ch == ']' && index > class_start {
                in_class = false;
            }
            index += 1;
            continue;
        }
        match ch {
            '[' => {
                in_class = true;
                class_start = index + 1;
                if chars.get(class_start) == Some(&'^') {
                    class_start += 1;
                }
                previous_quantifier = false;
            }
            '(' => {
                if chars.get(index + 1) == Some(&'?') {
                    let rest: String = chars.iter().skip(index + 2).take(2).collect();
                    if rest.starts_with(':') {
                        index += 1;
                    } else if rest == "P<" {
                        index += 2;
                    } else {
                        return Err(UNSUPPORTED);
                    }
                    index += 1;
                }
                previous_quantifier = false;
            }
            '$' => return Err(UNSUPPORTED),
            '|' => {
                greedy_only = false;
                previous_quantifier = false;
            }
            '{' | '*' | '+' | '?' => {
                if previous_quantifier {
                    return Err(UNSUPPORTED);
                }
                if ch == '{' {
                    index = scan_counted(&chars, index)?;
                }
                match chars.get(index + 1) {
                    Some('?') => {
                        greedy_only = false;
                        index += 1;
                    }
                    Some('+') => return Err(UNSUPPORTED),
                    _ => {}
                }
                previous_quantifier = true;
            }
            _ => previous_quantifier = false,
        }
        index += 1;
    }
    if in_class {
        return Err(UNSUPPORTED);
    }
    let regex = Regex::new(pattern).map_err(|_| UNSUPPORTED)?;
    Ok(PyRegex {
        regex,
        greedy_only,
        class_escapes,
    })
}

impl PyRegex {
    fn check_haystack(&self, haystack: &str) -> R<()> {
        if self.class_escapes
            && haystack
                .chars()
                .any(|ch| !ch.is_ascii() || ('\u{1c}'..='\u{1f}').contains(&ch))
        {
            return Err(UNSUPPORTED);
        }
        Ok(())
    }

    pub fn search(&self, haystack: &str) -> R<Option<String>> {
        self.check_haystack(haystack)?;
        Ok(self
            .regex
            .find(haystack)
            .map(|found| found.as_str().to_owned()))
    }

    fn template(&self, repl: &str) -> R<Vec<Piece>> {
        let groups = self.regex.captures_len();
        let chars: Vec<char> = repl.chars().collect();
        let mut pieces = Vec::new();
        let mut text = String::new();
        let mut index = 0;
        while index < chars.len() {
            let ch = chars[index];
            if ch != '\\' {
                text.push(ch);
                index += 1;
                continue;
            }
            let next = *chars.get(index + 1).ok_or(UNSUPPORTED)?;
            let group = match next {
                'g' => {
                    if chars.get(index + 2) != Some(&'<') {
                        return Err(UNSUPPORTED);
                    }
                    let close = chars[index + 3..]
                        .iter()
                        .position(|&c| c == '>')
                        .ok_or(UNSUPPORTED)?
                        + index
                        + 3;
                    let name: String = chars[index + 3..close].iter().collect();
                    index = close + 1;
                    Some(self.group_index(&name)?)
                }
                '1'..='9' => {
                    if chars.get(index + 2).is_some_and(char::is_ascii_digit) {
                        return Err(UNSUPPORTED);
                    }
                    index += 2;
                    let number = next as usize - '0' as usize;
                    if number >= groups {
                        return Err(UNSUPPORTED);
                    }
                    Some(number)
                }
                _ => {
                    let mapped = match next {
                        'a' => Some('\u{7}'),
                        'b' => Some('\u{8}'),
                        'f' => Some('\u{c}'),
                        'n' => Some('\n'),
                        'r' => Some('\r'),
                        't' => Some('\t'),
                        'v' => Some('\u{b}'),
                        '\\' => Some('\\'),
                        _ => None,
                    };
                    match mapped {
                        Some(value) => text.push(value),
                        None if next.is_ascii_alphanumeric() => return Err(UNSUPPORTED),
                        None => {
                            text.push('\\');
                            text.push(next);
                        }
                    }
                    index += 2;
                    None
                }
            };
            if let Some(group) = group {
                if !text.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut text)));
                }
                pieces.push(Piece::Group(group));
            }
        }
        if !text.is_empty() {
            pieces.push(Piece::Text(text));
        }
        Ok(pieces)
    }

    fn group_index(&self, name: &str) -> R<usize> {
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
            let number: usize = name.parse().map_err(|_| UNSUPPORTED)?;
            return if number < self.regex.captures_len() {
                Ok(number)
            } else {
                Err(UNSUPPORTED)
            };
        }
        self.regex
            .capture_names()
            .position(|candidate| candidate == Some(name))
            .ok_or(UNSUPPORTED)
    }

    pub fn substitute(&self, repl: &str, haystack: &str) -> R<String> {
        let pieces = self.template(repl)?;
        self.check_haystack(haystack)?;
        let mut out = String::new();
        let mut last = 0;
        let mut position = 0;
        let mut must_advance = false;
        while position <= haystack.len() {
            let Some(captures) = self.regex.captures_at(haystack, position) else {
                break;
            };
            let whole = captures.get(0).ok_or(UNSUPPORTED)?;
            if must_advance && whole.start() == position && whole.end() == position {
                if !self.greedy_only {
                    return Err(UNSUPPORTED);
                }
                must_advance = false;
                match haystack[position..].chars().next() {
                    Some(ch) => position += ch.len_utf8(),
                    None => break,
                }
                continue;
            }
            out.push_str(&haystack[last..whole.start()]);
            for piece in &pieces {
                match piece {
                    Piece::Text(text) => out.push_str(text),
                    Piece::Group(group) => {
                        if let Some(matched) = captures.get(*group) {
                            out.push_str(matched.as_str());
                        }
                    }
                }
            }
            last = whole.end();
            must_advance = whole.start() == whole.end();
            position = whole.end();
        }
        out.push_str(&haystack[last..]);
        Ok(out)
    }
}
