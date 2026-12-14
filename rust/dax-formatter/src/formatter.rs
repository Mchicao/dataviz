use dataviz_pycompat::is_space as is_py_space;
use regex::Regex;
use std::sync::LazyLock;

const KEYWORDS: [&str; 6] = ["RETURN", "VAR", "EVALUATE", "DEFINE", "MEASURE", "COLUMN"];

static WORD_CHAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}]$").expect("static word regex"));

pub enum RemoteResponse {
    Exception,
    HttpStatus,
    Ok200 {
        formatted: Option<String>,
        has_errors: bool,
    },
}

fn is_py_word(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric() || c == '_';
    }
    let mut buffer = [0_u8; 4];
    WORD_CHAR.is_match(c.encode_utf8(&mut buffer))
}

fn py_char_eq_ignore_case(actual: char, upper_ascii: u8) -> bool {
    match upper_ascii {
        b'I' => matches!(actual, 'I' | 'i' | '\u{0130}' | '\u{0131}'),
        b'S' => matches!(actual, 'S' | 's' | '\u{017f}'),
        b => actual == (b as char) || actual == (b.to_ascii_lowercase() as char),
    }
}

fn py_split_join_space(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_word = false;
    for ch in s.chars() {
        if is_py_space(ch) {
            in_word = false;
        } else {
            if !in_word && !out.is_empty() {
                out.push(' ');
            }
            out.push(ch);
            in_word = true;
        }
    }
    out
}

fn replace_keyword(code: &str, kw: &str, max_bytes: usize) -> Result<String, &'static str> {
    let kw_bytes = kw.as_bytes();
    let k = kw_bytes.len();
    let chars: Vec<(usize, char)> = code.char_indices().collect();
    if chars.len() < k {
        return Ok(code.to_owned());
    }
    let mut out = String::with_capacity(code.len() + 16);
    let mut idx = 0usize;
    while idx < chars.len() {
        if idx + k <= chars.len() {
            let before_ok = idx == 0 || !is_py_word(chars[idx - 1].1);
            let after_ok = idx + k == chars.len() || !is_py_word(chars[idx + k].1);
            if before_ok
                && after_ok
                && (0..k).all(|j| py_char_eq_ignore_case(chars[idx + j].1, kw_bytes[j]))
            {
                let start_byte = chars[idx].0;
                let end_byte = if idx + k < chars.len() {
                    chars[idx + k].0
                } else {
                    code.len()
                };
                out.push('\n');
                out.push_str(&code[start_byte..end_byte]);
                if out.len() > max_bytes {
                    return Err("output_budget");
                }
                idx += k;
                continue;
            }
        }
        out.push(chars[idx].1);
        idx += 1;
    }
    Ok(out)
}

fn expand_commas(code: &str, max_bytes: usize) -> Result<String, &'static str> {
    let mut out = String::with_capacity(code.len() + 32);
    let mut iter = code.chars().peekable();
    while let Some(ch) = iter.next() {
        if ch == ',' {
            out.push_str(",\n    ");
            if out.len() > max_bytes {
                return Err("output_budget");
            }
            while iter.peek().is_some_and(|&next| is_py_space(next)) {
                iter.next();
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn collapse_blank_lines(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    let mut out = String::with_capacity(code.len());
    let mut idx = 0usize;
    while idx < chars.len() {
        if chars[idx] == '\n' {
            let mut scan = idx + 1;
            let mut last_nl: Option<usize> = None;
            while scan < chars.len() && is_py_space(chars[scan]) {
                if chars[scan] == '\n' {
                    last_nl = Some(scan);
                }
                scan += 1;
            }
            if let Some(nl_pos) = last_nl {
                out.push('\n');
                idx = nl_pos + 1;
                continue;
            }
        }
        out.push(chars[idx]);
        idx += 1;
    }
    out
}

pub fn format_dax_local(dax_code: &str, max_bytes: usize) -> Result<String, &'static str> {
    if dax_code.is_empty() {
        return Ok(String::new());
    }
    let mut code = py_split_join_space(dax_code);
    for kw in KEYWORDS {
        code = replace_keyword(&code, kw, max_bytes)?;
    }
    if code.bytes().filter(|&b| b == b',').count() > 3 {
        code = expand_commas(&code, max_bytes)?;
    }
    code = collapse_blank_lines(&code);
    Ok(code.trim_matches(is_py_space).to_owned())
}

pub fn format_dax(
    dax_code: &str,
    requests_available: bool,
    remote_response: Option<&RemoteResponse>,
    max_bytes: usize,
) -> Result<String, &'static str> {
    if !requests_available {
        return format_dax_local(dax_code, max_bytes);
    }
    if dax_code.is_empty() || dax_code.trim_matches(is_py_space).is_empty() {
        return Ok(dax_code.to_owned());
    }
    match remote_response {
        None | Some(RemoteResponse::Exception) => format_dax_local(dax_code, max_bytes),
        Some(RemoteResponse::HttpStatus) => Ok(dax_code.to_owned()),
        Some(RemoteResponse::Ok200 {
            formatted,
            has_errors,
        }) => {
            if *has_errors {
                Ok(dax_code.to_owned())
            } else {
                let Some(text) = formatted else {
                    return Err("bad_remote_formatted");
                };
                if text.len() > max_bytes {
                    return Err("output_budget");
                }
                Ok(text.clone())
            }
        }
    }
}

pub fn format_measure(
    measure_name: &str,
    expression: &str,
    requests_available: bool,
    remote_response: Option<&RemoteResponse>,
    max_bytes: usize,
) -> Result<String, &'static str> {
    let formatted_expr = format_dax(expression, requests_available, remote_response, max_bytes)?;
    let total_len = measure_name
        .len()
        .saturating_add(4)
        .saturating_add(formatted_expr.len());
    if total_len > max_bytes {
        return Err("output_budget");
    }
    Ok(format!("{measure_name} = \n{formatted_expr}"))
}

pub fn validate_dax_syntax(dax_code: &str) -> (bool, String) {
    if dax_code.is_empty() || dax_code.trim_matches(is_py_space).is_empty() {
        return (false, "Código DAX vacío".to_owned());
    }

    let open_parens = dax_code.bytes().filter(|&b| b == b'(').count();
    let close_parens = dax_code.bytes().filter(|&b| b == b')').count();
    if open_parens != close_parens {
        return (
            false,
            format!("Paréntesis desbalanceados: {open_parens} abiertos, {close_parens} cerrados"),
        );
    }

    let quotes = dax_code.bytes().filter(|&b| b == b'"').count();
    if !quotes.is_multiple_of(2) {
        return (false, "Comillas desbalanceadas".to_owned());
    }

    let open_brackets = dax_code.bytes().filter(|&b| b == b'[').count();
    let close_brackets = dax_code.bytes().filter(|&b| b == b']').count();
    if open_brackets != close_brackets {
        return (
            false,
            format!(
                "Corchetes desbalanceados: {open_brackets} abiertos, {close_brackets} cerrados"
            ),
        );
    }

    (true, String::new())
}
