pub const MAX_CASED_CODE_POINT: char = '\u{052F}';

fn casing_supported(raw: &str) -> bool {
    raw.chars().all(|c| c <= MAX_CASED_CODE_POINT)
}

pub fn python_lower(raw: &str) -> Option<String> {
    casing_supported(raw).then(|| {
        const PHARYNGEAL_FRICATIVE: &str = "\u{0295}";
        const CASED_PLACEHOLDER: &str = "\u{10428}";

        if raw.contains('\u{03A3}') && raw.contains(PHARYNGEAL_FRICATIVE) {
            raw.replace(PHARYNGEAL_FRICATIVE, CASED_PLACEHOLDER)
                .to_lowercase()
                .replace(CASED_PLACEHOLDER, PHARYNGEAL_FRICATIVE)
        } else {
            raw.to_lowercase()
        }
    })
}

pub fn python_upper(raw: &str) -> Option<String> {
    if raw.is_ascii() {
        return Some(raw.to_ascii_uppercase());
    }
    casing_supported(raw).then(|| {
        let mut out = String::with_capacity(raw.len());
        for c in raw.chars() {
            match c {
                '\u{0277}' | '\u{027C}' => out.push(c),
                _ => out.extend(c.to_uppercase()),
            }
        }
        out
    })
}

fn casefold_special(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{00B5}' => "\u{03BC}",
        '\u{00DF}' => "ss",
        '\u{0149}' => "\u{02BC}n",
        '\u{017F}' => "s",
        '\u{01F0}' => "j\u{030C}",
        '\u{0345}' => "\u{03B9}",
        '\u{0390}' => "\u{03B9}\u{0308}\u{0301}",
        '\u{03B0}' => "\u{03C5}\u{0308}\u{0301}",
        '\u{03C2}' => "\u{03C3}",
        '\u{03D0}' => "\u{03B2}",
        '\u{03D1}' => "\u{03B8}",
        '\u{03D5}' => "\u{03C6}",
        '\u{03D6}' => "\u{03C0}",
        '\u{03F0}' => "\u{03BA}",
        '\u{03F1}' => "\u{03C1}",
        '\u{03F5}' => "\u{03B5}",
        _ => return None,
    })
}

pub fn python_casefold(raw: &str) -> Option<String> {
    if !casing_supported(raw) {
        return None;
    }
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match casefold_special(c) {
            Some(folded) => out.push_str(folded),
            None => out.extend(c.to_lowercase()),
        }
    }
    Some(out)
}

pub fn is_python_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1C}'..='\u{1F}').contains(&c)
}

pub fn python_strip(raw: &str) -> &str {
    raw.trim_matches(is_python_space)
}
