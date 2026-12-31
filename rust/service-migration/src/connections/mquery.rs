use super::{Extraction, unsupported};

const MAX_TOKENS: usize = 50_000;
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Expr {
    Null,
    Bool(bool),
    Number(String),
    Text(String),
    Name(String),
    Type(String),
    List(Vec<Expr>),
    Record(Vec<(String, Expr)>),
    Call(Box<Expr>, Vec<Expr>),
    Field(Box<Expr>, String),
    Row(String),
    Item(Box<Expr>, Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    Each(Box<Expr>),
    Let(Vec<(String, Expr)>, Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Token {
    Word(String),
    Quoted(String),
    Text(String),
    Number(String),
    Mark(&'static str),
}

const MARKS: [&str; 20] = [
    "=>", "<=", ">=", "<>", "..", "(", ")", "[", "]", "{", "}", ",", "=", "&", "<", ">", "+", "-",
    "*", "/",
];

fn text_literal(source: &str) -> Extraction<(String, usize)> {
    let mut value = String::new();
    let mut rest = source;
    loop {
        let end = rest.find('"').ok_or("a text in its query is not closed")?;
        value.push_str(&rest[..end]);
        rest = &rest[end + 1..];
        match rest.strip_prefix('"') {
            Some(after) => {
                value.push('"');
                rest = after;
            }
            None => return Ok((unescape(&value)?, source.len() - rest.len())),
        }
    }
}

fn unescape(source: &str) -> Extraction<String> {
    let mut value = String::new();
    let mut rest = source;
    while let Some(start) = rest.find("#(") {
        value.push_str(&rest[..start]);
        rest = &rest[start + 2..];
        let end = rest
            .find(')')
            .ok_or("a text in its query has an invalid escape")?;
        for code in rest[..end].split(',') {
            value.push(match code.trim() {
                "lf" => '\n',
                "cr" => '\r',
                "tab" => '\t',
                "#" => '#',
                code => u32::from_str_radix(code, 16)
                    .ok()
                    .filter(|_| matches!(code.len(), 4 | 8))
                    .and_then(char::from_u32)
                    .filter(|c| *c != '\0')
                    .ok_or("a text in its query has an invalid escape")?,
            });
        }
        rest = &rest[end + 1..];
    }
    value.push_str(rest);
    Ok(value)
}

fn tokens(source: &str) -> Extraction<Vec<Token>> {
    let mut found = Vec::new();
    read_tokens(source, false, &mut found)?;
    Ok(found)
}

pub(super) fn known_tokens(source: &str) -> Vec<Token> {
    let mut found = Vec::new();
    let _ = read_tokens(source, true, &mut found);
    found
}

fn read_tokens(source: &str, skip_unknown: bool, found: &mut Vec<Token>) -> Extraction<()> {
    let mut rest = source.trim_start_matches('\u{feff}').trim_start();
    while let Some(first) = rest.chars().next() {
        if found.len() >= MAX_TOKENS {
            return unsupported("its query is too long");
        }
        let used = if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            rest.find("*/")
                .ok_or("a comment in its query is not closed")?
                + 2
        } else if let Some(quoted) = rest.strip_prefix("#\"") {
            let (name, used) = text_literal(quoted)?;
            found.push(Token::Quoted(name));
            used + 2
        } else if let Some(quoted) = rest.strip_prefix('"') {
            let (text, used) = text_literal(quoted)?;
            found.push(Token::Text(text));
            used + 1
        } else if first.is_ascii_digit() {
            let mut used = 0;
            let mut previous = ' ';
            for c in rest.chars() {
                let next = rest[used + c.len_utf8()..].chars().next();
                let part = c.is_ascii_digit()
                    || (c == '.' && next.is_some_and(|c| c.is_ascii_digit()))
                    || (matches!(c, 'e' | 'E')
                        && next.is_some_and(|c| c.is_ascii_digit() || c == '-'))
                    || (c == '-' && matches!(previous, 'e' | 'E'));
                if !part {
                    break;
                }
                previous = c;
                used += c.len_utf8();
            }
            found.push(Token::Number(rest[..used].to_owned()));
            used
        } else if first.is_alphabetic() || matches!(first, '_' | '#') {
            let used = rest
                .char_indices()
                .skip(1)
                .find(|(at, c)| {
                    !(c.is_alphanumeric()
                        || *c == '_'
                        || (*c == '.'
                            && rest[at + 1..]
                                .chars()
                                .next()
                                .is_some_and(|c| c.is_alphabetic() || c == '_')))
                })
                .map_or(rest.len(), |(at, _)| at);
            found.push(Token::Word(rest[..used].to_owned()));
            used
        } else {
            match MARKS.into_iter().find(|mark| rest.starts_with(mark)) {
                Some(mark) => {
                    found.push(Token::Mark(mark));
                    mark.len()
                }
                None if skip_unknown => first.len_utf8(),
                None => return unsupported("its query uses syntax that is not supported"),
            }
        };
        rest = rest[used..].trim_start();
    }
    Ok(())
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    depth: usize,
    deepest: usize,
}

pub(super) fn parse(source: &str) -> Extraction<Expr> {
    let mut parser = Parser {
        tokens: tokens(source)?,
        at: 0,
        depth: 0,
        deepest: 0,
    };
    let found = parser.expression()?;
    if parser.word("meta") {
        parser.expression()?;
    }
    if parser.at != parser.tokens.len() {
        return unsupported("its query uses syntax that is not supported");
    }
    Ok(found)
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn mark(&mut self, mark: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Mark(found)) if *found == mark);
        self.at += usize::from(found);
        found
    }

    fn word(&mut self, word: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Word(found)) if found == word);
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, mark: &str) -> Extraction<()> {
        if self.mark(mark) {
            Ok(())
        } else {
            unsupported("its query uses syntax that is not supported")
        }
    }

    fn wrap(&mut self) -> Extraction<()> {
        self.deepest += 1;
        if self.deepest > MAX_DEPTH {
            return unsupported("its query is nested too deeply");
        }
        Ok(())
    }

    fn expression(&mut self) -> Extraction<Expr> {
        let sibling = std::mem::replace(&mut self.deepest, self.depth);
        self.wrap()?;
        self.depth += 1;
        let found = if self.word("let") {
            self.bindings()
        } else if self.word("each") {
            Ok(Expr::Each(Box::new(self.expression()?)))
        } else {
            self.binary(0)
        };
        self.depth -= 1;
        self.deepest = self.deepest.max(sibling);
        found
    }

    fn bindings(&mut self) -> Extraction<Expr> {
        let mut steps = Vec::new();
        loop {
            let name = self.name()?;
            self.expect("=")?;
            steps.push((name, self.expression()?));
            if !self.mark(",") {
                break;
            }
        }
        if !self.word("in") {
            return unsupported("its query uses syntax that is not supported");
        }
        Ok(Expr::Let(steps, Box::new(self.expression()?)))
    }

    fn name(&mut self) -> Extraction<String> {
        match self.peek().cloned() {
            Some(Token::Word(name) | Token::Quoted(name)) => {
                self.at += 1;
                Ok(name)
            }
            _ => unsupported("its query uses syntax that is not supported"),
        }
    }

    fn field_name(&mut self) -> Extraction<String> {
        let mut name = String::new();
        while !matches!(self.peek(), None | Some(Token::Mark("]" | "="))) {
            let part = match self.peek().cloned() {
                Some(Token::Word(part) | Token::Quoted(part) | Token::Number(part)) => part,
                _ => return unsupported("its query uses syntax that is not supported"),
            };
            self.at += 1;
            if !name.is_empty() {
                name.push(' ');
            }
            name.push_str(&part);
        }
        if name.is_empty() {
            return unsupported("its query uses syntax that is not supported");
        }
        Ok(name)
    }

    fn operator(&mut self, level: usize) -> Option<&'static str> {
        let (words, marks): (&[&'static str], &[&'static str]) = match level {
            0 => (&["or"], &[]),
            1 => (&["and"], &[]),
            2 => (&[], &["=", "<>", "<=", ">=", "<", ">"]),
            _ => (&[], &["&"]),
        };
        words
            .iter()
            .copied()
            .find(|word| self.word(word))
            .or_else(|| marks.iter().copied().find(|mark| self.mark(mark)))
    }

    fn binary(&mut self, level: usize) -> Extraction<Expr> {
        if level > 3 {
            return self.postfix();
        }
        let mut left = self.binary(level + 1)?;
        while let Some(operator) = self.operator(level) {
            let left_depth = std::mem::replace(&mut self.deepest, self.depth);
            let right = self.binary(level + 1)?;
            self.deepest = self.deepest.max(left_depth);
            self.wrap()?;
            left = Expr::Binary(operator, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn list(&mut self, end: &str) -> Extraction<Vec<Expr>> {
        let mut found = Vec::new();
        if self.mark(end) {
            return Ok(found);
        }
        loop {
            found.push(self.expression()?);
            if self.mark(end) {
                return Ok(found);
            }
            self.expect(",")?;
        }
    }

    fn postfix(&mut self) -> Extraction<Expr> {
        let mut found = self.primary()?;
        loop {
            if self.mark("(") {
                self.wrap()?;
                found = Expr::Call(Box::new(found), self.list(")")?);
            } else if self.mark("{") {
                self.wrap()?;
                let key = self.expression()?;
                self.expect("}")?;
                found = Expr::Item(Box::new(found), Box::new(key));
            } else if self.mark("[") {
                self.wrap()?;
                let name = self.field_name()?;
                self.expect("]")?;
                found = Expr::Field(Box::new(found), name);
            } else {
                return Ok(found);
            }
        }
    }

    fn primary(&mut self) -> Extraction<Expr> {
        let token = self
            .peek()
            .cloned()
            .ok_or("its query uses syntax that is not supported")?;
        self.at += 1;
        match token {
            Token::Text(text) => Ok(Expr::Text(text)),
            Token::Number(number) => Ok(Expr::Number(number)),
            Token::Quoted(name) => Ok(Expr::Name(name)),
            Token::Word(word) => match word.as_str() {
                "null" => Ok(Expr::Null),
                "true" => Ok(Expr::Bool(true)),
                "false" => Ok(Expr::Bool(false)),
                "type" => match self.peek().cloned() {
                    Some(Token::Word(name)) if name != "table" => {
                        self.at += 1;
                        Ok(Expr::Type(name))
                    }
                    _ => unsupported("its query declares a type that is not supported"),
                },
                "if" | "try" | "error" | "not" | "section" => {
                    unsupported("its query calculates values before loading them")
                }
                _ => Ok(Expr::Name(word)),
            },
            Token::Mark("-") => match self.peek().cloned() {
                Some(Token::Number(number)) => {
                    self.at += 1;
                    Ok(Expr::Number(format!("-{number}")))
                }
                _ => unsupported("its query calculates values before loading them"),
            },
            Token::Mark("(") => {
                let found = self.expression()?;
                self.expect(")")?;
                if self.mark("=>") {
                    return unsupported("its query defines a function");
                }
                Ok(found)
            }
            Token::Mark("{") => Ok(Expr::List(self.list("}")?)),
            Token::Mark("[") => self.record(),
            Token::Mark(_) => unsupported("its query uses syntax that is not supported"),
        }
    }

    fn record(&mut self) -> Extraction<Expr> {
        let mut fields = Vec::new();
        if self.mark("]") {
            return Ok(Expr::Record(fields));
        }
        loop {
            let name = self.field_name()?;
            if fields.is_empty() && self.mark("]") {
                return Ok(Expr::Row(name));
            }
            self.expect("=")?;
            fields.push((name, self.expression()?));
            if self.mark("]") {
                return Ok(Expr::Record(fields));
            }
            self.expect(",")?;
        }
    }
}

#[test]
fn mquery_limits_chains_by_tree_depth() {
    for suffix in ["()", "[x]", "{0}", " & x", " and x"] {
        assert!(parse(&format!("x{}", suffix.repeat(MAX_DEPTH - 1))).is_ok());
        assert_eq!(
            parse(&format!("x{}", suffix.repeat(2000))).unwrap_err(),
            "its query is nested too deeply"
        );
    }
    let calls = "()".repeat(MAX_DEPTH / 2);
    assert!(parse(&format!("(x{calls}){calls}")).is_err());
    assert!(parse(&format!("x{calls}{}", " & x".repeat(MAX_DEPTH / 2))).is_err());
    assert!(parse(&format!("{{{}x}}", "x(),".repeat(100))).is_ok());
}
