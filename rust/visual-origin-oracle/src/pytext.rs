use dataviz_pycompat::is_space as is_py_space;

pub fn lower(text: &str) -> String {
    text.to_lowercase()
}

pub fn collapse_space(text: &str) -> String {
    collapse_runs(text, is_py_space)
}

pub fn collapse_runs(text: &str, member: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_run = false;
    for ch in text.chars() {
        if member(ch) {
            if !in_run {
                out.push(' ');
                in_run = true;
            }
        } else {
            out.push(ch);
            in_run = false;
        }
    }
    out
}
