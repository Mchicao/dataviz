use super::{BYTES, Source, TEXT};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""(?:[^"\r\n]|"")*"|'(?:[^'\r\n]|'')+'|\[[^\[\]\r\n]+\]|[a-zA-Z_][a-zA-Z_0-9]*|[0-9]+(?:\.[0-9]+)?|&&|[=(),&+-]"#).unwrap()
});

pub struct Parser<'a> {
    tokens: Vec<&'a str>,
    pub refs: Vec<usize>,
}

pub fn index(columns: &[String], name: &str) -> Option<usize> {
    columns.iter().position(|c| c.eq_ignore_ascii_case(name))
}

fn string(token: &str) -> Option<String> {
    Some(
        token
            .strip_prefix('"')?
            .strip_suffix('"')?
            .replace("\"\"", "\""),
    )
}

impl<'a> Parser<'a> {
    pub fn new(input: &'a str) -> Option<Self> {
        if input.len() > 16384 {
            return None;
        }
        let mut tokens = Vec::new();
        let mut end = 0;
        for token in TOKEN.find_iter(input) {
            if tokens.len() >= 1024
                || token.len() > TEXT
                || !input[end..token.start()].trim().is_empty()
            {
                return None;
            }
            tokens.push(token.as_str());
            end = token.end();
        }
        tokens.reverse();
        input[end..].trim().is_empty().then_some(Self {
            tokens,
            refs: Vec::new(),
        })
    }

    pub fn done(&self) -> Option<()> {
        self.tokens.is_empty().then_some(())
    }

    pub fn take(&mut self, expected: &str) -> bool {
        if self
            .tokens
            .last()
            .is_some_and(|t| t.eq_ignore_ascii_case(expected))
        {
            self.tokens.pop();
            true
        } else {
            false
        }
    }

    pub fn require(&mut self, expected: &str) -> Option<()> {
        self.take(expected).then_some(())
    }

    pub fn sequence(&mut self, expected: &[&str]) -> Option<()> {
        expected.iter().try_for_each(|t| self.require(t))
    }

    pub fn name(&mut self) -> Option<String> {
        string(self.tokens.pop()?)
    }

    pub fn variable(&mut self) -> Option<&'a str> {
        let name = self.tokens.pop()?;
        (name.starts_with('_') && name.len() > 1).then_some(name)
    }

    pub fn table(&mut self, source: &Source) -> Option<()> {
        let token = self.tokens.pop()?;
        let name = if token.starts_with('\'') {
            token[1..token.len() - 1].replace("''", "'")
        } else {
            token.to_string()
        };
        name.eq_ignore_ascii_case(&source.table).then_some(())
    }

    pub fn column(&mut self, source: &Source, columns: &[String]) -> Option<usize> {
        let qualified = !self.tokens.last()?.starts_with('[');
        if qualified {
            self.table(source)?;
        }
        let name = self.tokens.pop()?.strip_prefix('[')?.strip_suffix(']')?;
        let i = index(columns, name)?;
        if qualified && (!columns.starts_with(&source.columns) || i >= source.columns.len()) {
            return None;
        }
        self.refs.push(i);
        Some(i)
    }

    pub fn expr(&mut self, source: &Source, columns: &[String]) -> Option<Expr> {
        self.parse(source, columns, 0, 0)
    }

    fn parse(
        &mut self,
        source: &Source,
        columns: &[String],
        depth: usize,
        min: u8,
    ) -> Option<Expr> {
        if depth >= 24 {
            return None;
        }
        let token = *self.tokens.last()?;
        let mut left = if self.take("(") {
            let inner = self.parse(source, columns, depth + 1, 0)?;
            self.require(")")?;
            inner
        } else if token.starts_with('[')
            || self
                .tokens
                .iter()
                .rev()
                .nth(1)
                .is_some_and(|s| s.starts_with('['))
        {
            Expr::Field(self.column(source, columns)?)
        } else if token.starts_with('"') {
            Expr::Literal(Value::String(self.name()?))
        } else if token.as_bytes()[0].is_ascii_digit() {
            if token.len() > 64 {
                return None;
            }
            let literal = Value::Number(self.tokens.pop()?.parse().ok()?);
            number(&literal)?;
            Expr::Literal(literal)
        } else {
            let op = self.tokens.pop()?.to_ascii_uppercase();
            if op == "TRUE" && self.tokens.last() != Some(&"(") {
                Expr::Literal(Value::Bool(true))
            } else {
                self.require("(")?;
                let mut args = Vec::new();
                if !self.take(")") {
                    loop {
                        args.push(self.parse(source, columns, depth + 1, 0)?);
                        if self.take(")") {
                            break;
                        }
                        self.require(",")?;
                    }
                }
                match (op.as_str(), args.len()) {
                    ("TRUE" | "BLANK", 0)
                    | ("LEN" | "NOT" | "ISBLANK", 1)
                    | ("LEFT" | "RIGHT" | "COALESCE", 2)
                    | ("IF", 3) => (),
                    ("SWITCH", n) if n >= 4 && n.is_multiple_of(2) => (),
                    _ => return None,
                }
                Expr::Call(op, args)
            }
        };
        let mut chain = 0;
        while let Some(&op) = self.tokens.last() {
            let priority = match op {
                "&&" => 1,
                "=" => 2,
                "&" => 3,
                "+" | "-" => 4,
                _ => break,
            };
            if priority < min {
                break;
            }
            chain += 1;
            if chain + depth >= 24 {
                return None;
            }
            self.tokens.pop();
            let right = self.parse(source, columns, depth + chain, priority + 1)?;
            left = Expr::Call(op.to_string(), vec![left, right]);
        }
        Some(left)
    }
}

pub enum Expr {
    Literal(Value),
    Field(usize),
    Call(String, Vec<Expr>),
}

pub struct Budget {
    steps: usize,
    text: usize,
}

impl Budget {
    pub fn new() -> Self {
        Self {
            steps: 4_000_000,
            text: BYTES * 8,
        }
    }

    fn copy(&mut self, value: &Value) -> Option<Value> {
        self.steps = self.steps.checked_sub(1)?;
        if let Some(s) = value.as_str() {
            if s.len() > TEXT {
                return None;
            }
            self.text = self.text.checked_sub(s.len())?;
        }
        Some(value.clone())
    }
}

fn number(value: &Value) -> Option<f64> {
    if value.is_null() {
        Some(0.0)
    } else {
        value.as_f64().filter(|n| n.is_finite())
    }
}

pub fn numeric(n: f64) -> Option<Value> {
    n.is_finite().then(|| Value::from(n))
}

fn text(v: &Value) -> Option<&str> {
    if v.is_null() { Some("") } else { v.as_str() }
}

fn equal(a: &Value, b: &Value) -> Option<bool> {
    if a.is_string() || b.is_string() {
        Some(text(a)?.eq_ignore_ascii_case(text(b)?))
    } else if a.is_boolean() || b.is_boolean() {
        Some(
            a.as_bool().unwrap_or(false) == b.as_bool().unwrap_or(false)
                && (a.is_boolean() || a.is_null())
                && (b.is_boolean() || b.is_null()),
        )
    } else {
        Some(number(a)? == number(b)?)
    }
}

impl Expr {
    pub fn eval(&self, row: &[Value], budget: &mut Budget) -> Option<Value> {
        let (op, args) = match self {
            Self::Field(i) => return budget.copy(row.get(*i)?),
            Self::Literal(v) => return budget.copy(v),
            Self::Call(op, args) => (op.as_str(), args),
        };
        budget.steps = budget.steps.checked_sub(1)?;
        let mut eval = |i: usize| args[i].eval(row, budget);
        match op {
            "TRUE" => Some(Value::Bool(true)),
            "BLANK" => Some(Value::Null),
            "IF" => {
                let cond = eval(0)?.as_bool()?;
                eval(if cond { 1 } else { 2 })
            }
            "SWITCH" => {
                let pivot = eval(0)?;
                for i in (1..args.len() - 1).step_by(2) {
                    if equal(&pivot, &eval(i)?)? {
                        return eval(i + 1);
                    }
                }
                eval(args.len() - 1)
            }
            "COALESCE" => {
                let v = eval(0)?;
                if v.is_null() { eval(1) } else { Some(v) }
            }
            "ISBLANK" => Some(Value::Bool(eval(0)?.is_null())),
            "NOT" => Some(Value::Bool(!eval(0)?.as_bool()?)),
            "&&" => Some(Value::Bool(eval(0)?.as_bool()? && eval(1)?.as_bool()?)),
            "=" => Some(Value::Bool(equal(&eval(0)?, &eval(1)?)?)),
            "&" => {
                let s = format!("{}{}", text(&eval(0)?)?, text(&eval(1)?)?);
                (s.len() <= TEXT).then_some(Value::String(s))
            }
            "LEN" => Some(Value::from(text(&eval(0)?)?.chars().count())),
            "LEFT" | "RIGHT" => {
                let v = eval(0)?;
                let s = text(&v)?;
                let count = number(&eval(1)?)?;
                if count < 0.0 || count.fract() != 0.0 {
                    return None;
                }
                let n = count as usize;
                Some(Value::String(if op == "LEFT" {
                    s.chars().take(n).collect()
                } else {
                    s.chars()
                        .skip(s.chars().count().saturating_sub(n))
                        .collect()
                }))
            }
            "+" | "-" => {
                let a = eval(0)?;
                let b = eval(1)?;
                if a.is_null() && b.is_null() {
                    return Some(Value::Null);
                }
                numeric(if op == "+" {
                    number(&a)? + number(&b)?
                } else {
                    number(&a)? - number(&b)?
                })
            }
            _ => None,
        }
    }
}
