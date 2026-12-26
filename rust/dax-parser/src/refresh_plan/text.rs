use regex::Regex;

pub const SPACE: &str = r"[\s\x1c-\x1f]";
pub const WORD: &str = r"[\p{L}\p{N}_]";
pub const BOUNDARY: &str = r"(?:^|[^\p{L}\p{N}_])";

const DOTLESS_I: char = '\u{131}';

pub fn is_space(character: char) -> bool {
    character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
}

pub fn fold(name: &str) -> String {
    let mut folded = String::with_capacity(name.len());
    for character in name.chars() {
        if character == DOTLESS_I {
            folded.push(character);
        } else {
            folded.extend(
                character
                    .to_lowercase()
                    .flat_map(char::to_uppercase)
                    .flat_map(char::to_lowercase),
            );
        }
    }
    folded
}

pub fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("planner patterns are valid")
}

pub fn call(functions: &str) -> Regex {
    pattern(&format!(r"{BOUNDARY}(?i:{functions}){SPACE}*\("))
}
