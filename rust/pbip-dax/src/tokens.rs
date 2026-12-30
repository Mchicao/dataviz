use dataviz_pycompat::{casefold, is_alnum, is_space, py_isalpha};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Table,
    Bracket,
    Word,
    Symbol,
}

#[derive(Debug)]
pub struct Token {
    pub kind: Kind,
    pub name: String,
    pub start: usize,
    pub end: usize,
}

impl Token {
    pub fn is(&self, kind: Kind, name: &str) -> bool {
        self.kind == kind && self.name == name
    }
}

fn delimited(rest: &str, close: char) -> Option<(String, usize)> {
    let mut name = String::new();
    let mut inner = rest.char_indices().skip(1).peekable();
    while let Some((at, character)) = inner.next() {
        if character != close {
            name.push(character);
        } else if inner.next_if(|(_, next)| *next == close).is_some() {
            name.push(close);
        } else {
            return Some((casefold(&name), at + close.len_utf8()));
        }
    }
    None
}

pub fn tokenize(text: &str) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut start = 0;
    while let Some(first) = text[start..].chars().next() {
        let rest = &text[start..];
        if is_space(first) {
            start += first.len_utf8();
            continue;
        }
        if rest.starts_with("--") || rest.starts_with("//") {
            start += rest.find(['\r', '\n']).unwrap_or(rest.len());
            continue;
        }
        if let Some(comment) = rest.strip_prefix("/*") {
            start += comment.find("*/")? + 4;
            continue;
        }
        let (kind, (name, length)) = match first {
            '"' => (Kind::Text, delimited(rest, '"')?),
            '\'' => (Kind::Table, delimited(rest, '\'')?),
            '[' => (Kind::Bracket, delimited(rest, ']')?),
            _ if py_isalpha(first) || first == '_' => {
                let length = rest
                    .find(|next| !is_alnum(next) && !matches!(next, '_' | '.' | '$'))
                    .unwrap_or(rest.len());
                (Kind::Word, (casefold(&rest[..length]), length))
            }
            _ => (Kind::Symbol, (first.to_string(), first.len_utf8())),
        };
        let end = start + length;
        tokens.push(Token {
            kind,
            name,
            start,
            end,
        });
        start = end;
    }
    Some(tokens)
}
