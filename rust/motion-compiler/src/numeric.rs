pub const FFRAMES_VERSION: &str = "1.2.0";
pub const MAX_SCENE_COUNT: usize = 30;
pub const MAX_ROW_COUNT: usize = 10_000;
pub const MAX_INT_DIGITS: usize = 256;
pub const MAX_REFERENCE_BYTES: usize = 1024;

#[derive(Debug)]
pub struct NumericError;

pub fn is_int_token(token: &str) -> bool {
    !token.contains('.') && !token.contains('e') && !token.contains('E')
}

pub fn int_token_is_bounded(token: &str) -> bool {
    let digits = token.strip_prefix('-').unwrap_or(token);
    !digits.is_empty()
        && digits.len() <= MAX_INT_DIGITS
        && digits.bytes().all(|b| b.is_ascii_digit())
}

pub fn token_f64(token: &str) -> Result<f64, NumericError> {
    let value: f64 = token.parse().map_err(|_| NumericError)?;
    if !value.is_finite() {
        return Err(NumericError);
    }
    Ok(value)
}

pub fn int_exact_f64(token: &str) -> Result<f64, NumericError> {
    let exact: i128 = token.parse().map_err(|_| NumericError)?;
    if !(-9_007_199_254_740_992..=9_007_199_254_740_992).contains(&exact) {
        return Err(NumericError);
    }
    Ok(exact as f64)
}

pub use dataviz_pycompat::float_repr as python_repr_f64;

pub fn fmt6(value: f64) -> String {
    format!("{value:.6}")
}

pub fn vtt_millis(seconds: f64) -> Result<i64, NumericError> {
    let value = (seconds * 1000.0).round_ties_even();
    if !value.is_finite() || value < 0.0 || value > 9_007_199_254_740_992.0 {
        return Err(NumericError);
    }
    Ok(value as i64)
}

pub fn vtt_time(seconds: f64) -> Result<String, NumericError> {
    let mut remaining = vtt_millis(seconds)?;
    let hours = remaining / 3_600_000;
    remaining %= 3_600_000;
    let minutes = remaining / 60_000;
    remaining %= 60_000;
    let whole_seconds = remaining / 1000;
    let millis = remaining % 1000;
    Ok(format!(
        "{hours:02}:{minutes:02}:{whole_seconds:02}.{millis:03}"
    ))
}

pub fn rust_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for character in text.chars() {
        let code = character as u32;
        if character == '\\' {
            out.push_str("\\\\");
        } else if character == '"' {
            out.push_str("\\\"");
        } else if code < 32 || code == 127 {
            out.push_str(&format!("\\u{{{code:x}}}"));
        } else {
            out.push(character);
        }
    }
    out.push('"');
    out
}

pub fn vtt_cue(title: &str, value_text: &str, annotation: &str) -> String {
    let mut cue = format!("{title}: {value_text}");
    if !annotation.is_empty() {
        cue.push_str(&format!(". {annotation}"));
    }
    cue.replace(['\r', '\n'], " ")
        .replace("-->", "\u{2192}")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
