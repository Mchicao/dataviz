const PREVIOUS: &str = "PREVIOUS_VALUE";
const KEYWORDS: [&str; 11] = [
    "AND", "CASE", "ELSE", "ELSEIF", "END", "IF", "IN", "NOT", "OR", "THEN", "WHEN",
];

fn split<'a>(text: &'a str, separators: &[char]) -> Option<Vec<(char, &'a str)>> {
    let mut pieces = Vec::new();
    let mut flat = String::new();
    let (mut depth, mut from, mut sign) = (0, 0, '+');
    let (mut quote, mut last) = (None, ' ');
    let mut has_operand = false;
    for (at, letter) in text.char_indices() {
        let is_comment = last == '/' && matches!(letter, '/' | '*');
        last = letter;
        if let Some(open) = quote {
            if letter == open {
                quote = None;
            }
            continue;
        }
        if is_comment {
            return None;
        }
        match letter {
            '\'' | '"' => quote = Some(letter),
            '[' => quote = Some(']'),
            '(' | '{' => depth += 1,
            ')' | '}' if depth == 0 => return None,
            ')' | '}' => depth -= 1,
            _ if depth > 0 => {}
            '<' | '>' | '=' | '!' => return None,
            _ if has_operand && separators.contains(&letter) => {
                pieces.push((sign, text[from..at].trim()));
                (sign, from, has_operand) = (letter, at + 1, false);
                flat.push(' ');
                continue;
            }
            '+' | '-' | '*' | '/' | '%' | '^' => {
                has_operand = false;
                flat.push(' ');
                continue;
            }
            _ if letter.is_whitespace() => {
                flat.push(' ');
                continue;
            }
            _ => flat.push(letter),
        }
        has_operand = true;
    }
    let is_worded = flat
        .split_whitespace()
        .any(|word| KEYWORDS.contains(&word.to_ascii_uppercase().as_str()));
    if depth > 0 || quote.is_some() || !has_operand || is_worded {
        return None;
    }
    pieces.push((sign, text[from..].trim()));
    Some(pieces)
}

fn unwrapped(text: &str) -> &str {
    let mut text = text.trim();
    while let Some(inner) = text
        .strip_prefix('(')
        .and_then(|text| text.strip_suffix(')'))
        && split(inner, &[]).is_some()
    {
        text = inner.trim();
    }
    text
}

fn start(piece: &str) -> Option<&str> {
    let piece = unwrapped(piece);
    let name = piece.get(..PREVIOUS.len())?;
    let number = piece[PREVIOUS.len()..]
        .trim_start()
        .strip_prefix('(')?
        .strip_suffix(')')?
        .trim();
    let digits = number.strip_prefix('-').unwrap_or(number);
    let (whole, part) = digits.split_once('.').unwrap_or((digits, "0"));
    let is_number = [whole, part]
        .iter()
        .all(|text| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()));
    (name.eq_ignore_ascii_case(PREVIOUS) && is_number).then_some(number)
}

pub fn running(formula: &str) -> Option<String> {
    if formula.to_ascii_uppercase().matches(PREVIOUS).count() != 1 {
        return None;
    }
    let formula = unwrapped(formula);
    let sums = split(formula, &['+', '-'])?;
    let (pieces, operator, function) = if sums.len() > 1 {
        (sums, '+', "SUM")
    } else {
        if split(formula, &['/', '%'])?.len() > 1 {
            return None;
        }
        (split(formula, &['*'])?, '*', "PRODUCT")
    };
    let own = pieces
        .iter()
        .position(|(sign, piece)| *sign != '-' && start(piece).is_some())?;
    let first = start(pieces[own].1)?;
    let mut value = String::new();
    for (index, (sign, piece)) in pieces.iter().enumerate() {
        if index == own {
            continue;
        }
        if !value.is_empty() {
            value.push_str(&format!(" {sign} "));
        } else if *sign == '-' {
            value.push('-');
        }
        value.push_str(piece);
    }
    (!value.is_empty()).then(|| {
        format!(
            "IF RUNNING_COUNT({value}) = INDEX() THEN {first} {operator} RUNNING_{function}({value}) END"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::running;

    #[test]
    fn the_accumulating_forms_become_running_functions() {
        for (formula, start, function, value) in [
            ("PREVIOUS_VALUE(0) + SUM([a])", "0 +", "SUM", "SUM([a])"),
            (
                "(SUM([a]) + previous_value( 10.5 ))",
                "10.5 +",
                "SUM",
                "SUM([a])",
            ),
            (
                "PREVIOUS_VALUE(-2) - SUM([a])*2 + SUM([b])",
                "-2 +",
                "SUM",
                "-SUM([a])*2 + SUM([b])",
            ),
            (
                "SUM([a]) + PREVIOUS_VALUE(0) - SUM([x + y])",
                "0 +",
                "SUM",
                "SUM([a]) - SUM([x + y])",
            ),
            (
                "PREVIOUS_VALUE(1) * (1 + SUM([a]))",
                "1 *",
                "PRODUCT",
                "(1 + SUM([a]))",
            ),
            (
                "MAX([a]) * (PREVIOUS_VALUE(1)) * -MIN([b])",
                "1 *",
                "PRODUCT",
                "MAX([a]) * -MIN([b])",
            ),
        ] {
            assert_eq!(
                running(formula),
                Some(format!(
                    "IF RUNNING_COUNT({value}) = INDEX() THEN {start} RUNNING_{function}({value}) END"
                )),
                "{formula}"
            );
        }
    }

    #[test]
    fn every_other_recursive_form_is_left_alone() {
        for formula in [
            "PREVIOUS_VALUE(0)",
            "SUM([a]) - PREVIOUS_VALUE(0)",
            "-PREVIOUS_VALUE(0) + SUM([a])",
            "SUM([a]) * +PREVIOUS_VALUE(0) + 1",
            "PREVIOUS_VALUE(0) * 0.5 + SUM([a])",
            "PREVIOUS_VALUE(1) * SUM([a]) / SUM([b])",
            "PREVIOUS_VALUE(1) / SUM([a])",
            "PREVIOUS_VALUE(0) + PREVIOUS_VALUE(0)",
            "PREVIOUS_VALUE(SUM([a])) + SUM([a])",
            "PREVIOUS_VALUE('') + ATTR([a])",
            "MAX(PREVIOUS_VALUE(0), SUM([a]))",
            "IF SUM([a]) > 0 THEN PREVIOUS_VALUE(0) + 1 END",
            "PREVIOUS_VALUE(0) + SUM([a]) > 5",
            "PREVIOUS_VALUE(0) + IF TRUE THEN 1 ELSE 2 END",
            "PREVIOUS_VALUE(0) + SUM([a]) // + 1",
            "(PREVIOUS_VALUE(0)) + (SUM([a])",
        ] {
            assert_eq!(running(formula), None, "{formula}");
        }
    }
}
