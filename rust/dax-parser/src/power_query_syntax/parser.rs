use regex::Regex;
use serde::Serialize;
use std::collections::HashSet;
use std::sync::LazyLock;

const SOURCE_BYTES: usize = 128 * 1024;
const TOKENS: usize = 12_000;
const NESTING: usize = 1_000;

static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?s)^(?:(?P<space>[\s\x1c-\x1f]+|//[^\r\n]*|/\*.*?\*/)",
        r#"|(?P<quoted>#?"(?:""|[^"])*")"#,
        r"|(?P<invalid>#table[\p{L}\p{N}_])",
        r"|(?P<name>#table|[A-Za-z_][\p{L}\p{N}_]*(?:\.[A-Za-z_][\p{L}\p{N}_]*)*)",
        r"|(?P<number>-?\p{Nd}+(?:\.\p{Nd}+)?)",
        r"|(?P<symbol><>|<=|>=|[&=<>()\[\]{},]))",
    ))
    .expect("the token pattern is valid")
});
static DECIMAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\p{Nd}$").expect("the decimal pattern is valid"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Budget,
    Invalid,
    Unsupported,
}

impl Error {
    pub fn code(self) -> &'static str {
        match self {
            Self::Budget => "m_budget",
            Self::Invalid => "m_invalid",
            Self::Unsupported => "m_unsupported",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Binding,
    Call,
    Each,
    Field,
    Let,
    List,
    Name,
    Not,
    Number,
    Operation,
    Record,
    Select,
    Text,
    Type,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Node(pub Kind, pub String, pub usize);

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Quoted,
    Name,
    Number,
    Symbol,
}

#[derive(Clone, Copy)]
struct Token<'a> {
    kind: TokenKind,
    text: &'a str,
}

fn tokenize(source: &str) -> Result<Vec<Token<'_>>, Error> {
    let mut tokens = Vec::new();
    let mut rest = source;
    while !rest.is_empty() {
        let captures = TOKEN.captures(rest).ok_or(Error::Unsupported)?;
        let text = &rest[..captures[0].len()];
        rest = &rest[text.len()..];
        if captures.name("space").is_some() {
            continue;
        }
        let kind = [
            ("quoted", TokenKind::Quoted),
            ("name", TokenKind::Name),
            ("number", TokenKind::Number),
            ("symbol", TokenKind::Symbol),
        ]
        .into_iter()
        .find_map(|(group, kind)| captures.name(group).map(|_| kind))
        .ok_or(Error::Unsupported)?;
        tokens.push(Token { kind, text });
        if tokens.len() > TOKENS {
            return Err(Error::Budget);
        }
    }
    Ok(tokens)
}

fn is_decimal(character: char) -> bool {
    DECIMAL.is_match(character.encode_utf8(&mut [0; 4]))
}

fn hex_digit(character: char) -> Option<u32> {
    if character.is_ascii() {
        return character.to_digit(16);
    }
    if !is_decimal(character) {
        return None;
    }
    let preceding = (0..u32::from(character))
        .rev()
        .map_while(char::from_u32)
        .take_while(|previous| is_decimal(*previous))
        .fold(0, |count, _| (count + 1) % 10);
    Some(preceding)
}

fn escape(item: &str) -> Result<char, Error> {
    match item {
        "cr" => Ok('\r'),
        "lf" => Ok('\n'),
        "tab" => Ok('\t'),
        "#" => Ok('#'),
        _ => {
            if !matches!(item.chars().count(), 4 | 8) {
                return Err(Error::Unsupported);
            }
            let code = item
                .chars()
                .try_fold(0, |code, digit| Some(code * 16 + hex_digit(digit)?))
                .ok_or(Error::Unsupported)?;
            char::from_u32(code).ok_or(Error::Invalid)
        }
    }
}

fn unquote(raw: &str) -> Result<String, Error> {
    let raw = raw.replace("\"\"", "\"");
    let mut result = String::with_capacity(raw.len());
    let mut rest = raw.as_str();
    while let Some((before, escaped)) = rest.split_once("#(") {
        let Some((items, after)) = escaped.split_once(')') else {
            break;
        };
        result.push_str(before);
        for item in items.split(',') {
            result.push(escape(item)?);
        }
        rest = after;
    }
    result.push_str(rest);
    Ok(result)
}

fn precedence(operator: &str) -> u8 {
    match operator {
        "or" => 1,
        "and" => 2,
        "=" | "<>" => 3,
        "<" | ">" | "<=" | ">=" => 4,
        "&" => 5,
        _ => 0,
    }
}

struct Parser<'a> {
    tokens: Vec<Token<'a>>,
    index: usize,
    nesting: usize,
    nodes: Vec<Node>,
}

impl<'a> Parser<'a> {
    fn emit(&mut self, kind: Kind, value: impl Into<String>, children: usize) {
        self.nodes.push(Node(kind, value.into(), children));
    }

    fn enter(&mut self) -> Result<(), Error> {
        self.nesting += 1;
        if self.nesting > NESTING {
            return Err(Error::Budget);
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.nesting -= 1;
    }

    fn peek(&self) -> Option<Token<'a>> {
        self.tokens.get(self.index).copied()
    }

    fn take(&mut self) -> Result<Token<'a>, Error> {
        let token = self.peek().ok_or(Error::Invalid)?;
        self.index += 1;
        Ok(token)
    }

    fn accept(&mut self, text: &str) -> bool {
        let accepted = self.peek().is_some_and(|token| token.text == text);
        self.index += usize::from(accepted);
        accepted
    }

    fn expect(&mut self, text: &str) -> Result<(), Error> {
        if self.accept(text) {
            Ok(())
        } else {
            Err(Error::Unsupported)
        }
    }

    fn name(&mut self) -> Result<String, Error> {
        let token = self.take()?;
        if let Some(quoted) = token.text.strip_prefix("#\"") {
            return unquote(&quoted[..quoted.len() - 1]);
        }
        if token.kind == TokenKind::Name {
            Ok(token.text.to_owned())
        } else {
            Err(Error::Unsupported)
        }
    }

    fn field_name(&mut self) -> Result<String, Error> {
        let quoted = self
            .peek()
            .is_some_and(|token| token.kind == TokenKind::Quoted);
        let mut name = self.name()?;
        if !quoted {
            while let Some(token) = self.peek().filter(|token| token.kind == TokenKind::Name) {
                name.push(' ');
                name.push_str(token.text);
                self.index += 1;
            }
        }
        Ok(name)
    }

    fn items(&mut self, stop: &str) -> Result<usize, Error> {
        if self.accept(stop) {
            return Ok(0);
        }
        self.enter()?;
        let mut count = 0;
        loop {
            self.expression(1)?;
            count += 1;
            if !self.accept(",") {
                break;
            }
        }
        self.expect(stop)?;
        self.leave();
        Ok(count)
    }

    fn bindings(
        &mut self,
        stop: &str,
        read_name: fn(&mut Self) -> Result<String, Error>,
    ) -> Result<usize, Error> {
        self.enter()?;
        let mut names = HashSet::new();
        let mut count = 0;
        loop {
            let name = read_name(self)?;
            self.expect("=")?;
            self.expression(1)?;
            names.insert(name.clone());
            self.emit(Kind::Binding, name, 1);
            count += 1;
            if !self.accept(",") {
                break;
            }
        }
        self.expect(stop)?;
        if names.len() != count {
            return Err(Error::Invalid);
        }
        self.leave();
        Ok(count)
    }

    fn expression(&mut self, minimum: u8) -> Result<(), Error> {
        self.enter()?;
        self.primary()?;
        while let Some(operator) = self.peek() {
            let precedence = precedence(operator.text);
            if precedence < minimum {
                break;
            }
            self.index += 1;
            self.expression(precedence + 1)?;
            self.emit(Kind::Operation, operator.text, 2);
        }
        self.leave();
        Ok(())
    }

    fn primary(&mut self) -> Result<(), Error> {
        self.enter()?;
        let token = self.take()?;
        match (token.kind, token.text) {
            (_, "let") => {
                let count = self.bindings("in", Self::name)?;
                self.expression(1)?;
                self.emit(Kind::Let, "", count + 1);
            }
            (_, "each") => {
                self.expression(1)?;
                self.emit(Kind::Each, "", 1);
            }
            (_, "type") => {
                let name = self.name()?;
                self.emit(Kind::Type, name, 0);
            }
            (_, "not") => {
                self.expression(6)?;
                self.emit(Kind::Not, "", 1);
            }
            (_, "(") => {
                self.expression(1)?;
                self.expect(")")?;
            }
            (_, "{") => {
                let count = self.items("}")?;
                self.emit(Kind::List, "", count);
            }
            (_, "[") => {
                if self.accept("]") {
                    self.emit(Kind::Record, "", 0);
                    self.leave();
                    return Ok(());
                }
                let start = self.index;
                let name = self.field_name()?;
                if self.accept("]") {
                    self.emit(Kind::Field, name, 0);
                } else {
                    self.index = start;
                    let count = self.bindings("]", Self::field_name)?;
                    self.emit(Kind::Record, "", count);
                }
            }
            (TokenKind::Quoted, text) => {
                let (kind, quoted) = match text.strip_prefix('#') {
                    Some(quoted) => (Kind::Name, quoted),
                    None => (Kind::Text, text),
                };
                let value = unquote(&quoted[1..quoted.len() - 1])?;
                self.emit(kind, value, 0);
            }
            (TokenKind::Number, text) => self.emit(Kind::Number, text, 0),
            (TokenKind::Name, text) => self.emit(Kind::Name, text, 0),
            (TokenKind::Symbol, _) => return Err(Error::Unsupported),
        }
        self.postfix()?;
        self.leave();
        Ok(())
    }

    fn postfix(&mut self) -> Result<(), Error> {
        loop {
            if self.accept("(") {
                let count = self.items(")")?;
                self.emit(Kind::Call, "", count + 1);
            } else if self.accept("{") {
                self.expression(1)?;
                self.expect("}")?;
                self.emit(Kind::Select, "", 2);
            } else if self.accept("[") {
                let name = self.field_name()?;
                self.expect("]")?;
                self.emit(Kind::Field, name, 1);
            } else {
                return Ok(());
            }
        }
    }
}

pub fn parse(source: &str) -> Result<Vec<Node>, Error> {
    if source.len() > SOURCE_BYTES {
        return Err(Error::Budget);
    }
    let mut parser = Parser {
        tokens: tokenize(source)?,
        index: 0,
        nesting: 0,
        nodes: Vec::new(),
    };
    parser.expression(1)?;
    if parser.index != parser.tokens.len() {
        return Err(Error::Unsupported);
    }
    Ok(parser.nodes)
}
