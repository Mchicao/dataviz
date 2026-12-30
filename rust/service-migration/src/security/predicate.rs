use std::cell::Cell;

use serde_json::{Value, json};

pub const DATA_ROLE_PREFIX: &str = "data_role:";
pub const ASSIGNED_ROLE_PREFIX: &str = "data_role_assigned:";
const MAX_SOURCE_CHARS: usize = 20_000;
const MAX_TOKENS: usize = 4_096;
const MAX_DEPTH: usize = 48;
const MAX_NODES: usize = 4_096;
pub const MAX_POLICY_WORK: usize = 1 << 20;
pub(crate) const TOO_MUCH_WORK: &str = "the policy needs more work than this version allows";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Tableau,
    Dax,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsupported(pub String);

pub type Translation<T> = Result<T, Unsupported>;

pub fn unsupported<T>(reason: impl Into<String>) -> Translation<T> {
    Err(Unsupported(reason.into()))
}

#[derive(Debug, Clone, PartialEq)]
pub enum Predicate {
    Null,
    Bool(bool),
    Text(String),
    Number(String),
    Field {
        entity: String,
        name: String,
        data_type: String,
    },
    Identity,
    Role(String),
    AssignedRole(String),
    Not(Box<Predicate>),
    Binary(&'static str, Box<Predicate>, Box<Predicate>),
    Call(&'static str, Vec<Predicate>),
    When(Vec<(Predicate, Predicate)>, Box<Predicate>),
}

pub trait FieldResolver {
    fn resolve(&self, table: Option<&str>, name: &str, depth: usize) -> Translation<Predicate>;
}

pub fn user_literal(name: &str) -> Predicate {
    let name = name.trim();
    if name.contains('@') {
        Predicate::Binary(
            "eq",
            Box::new(Predicate::Call("lower", vec![Predicate::Identity])),
            Box::new(Predicate::Text(name.to_lowercase())),
        )
    } else {
        Predicate::Role(name.to_owned())
    }
}

#[derive(Debug)]
pub struct Work(Cell<usize>);

impl Work {
    pub fn with_limit(limit: usize) -> Self {
        Self(Cell::new(limit))
    }

    pub fn unlimited() -> Self {
        Self(Cell::new(usize::MAX))
    }

    pub(crate) fn charge(&self, nodes: usize) -> bool {
        let remaining = self.0.get().saturating_sub(nodes);
        self.0.set(remaining);
        remaining > 0
    }

    pub(crate) fn is_exhausted(&self) -> bool {
        self.0.get() == 0
    }

    fn combine(
        &self,
        items: impl IntoIterator<Item = Predicate>,
        op: &'static str,
        neutral: bool,
    ) -> Predicate {
        let items: Vec<Predicate> = items.into_iter().collect();
        if !self.charge(items.iter().map(nodes).sum()) {
            return Predicate::Bool(neutral);
        }
        let mut kept: Vec<Predicate> = Vec::new();
        for item in items {
            match self.truth(item) {
                Predicate::Bool(value) if value == neutral => {}
                Predicate::Bool(value) => return Predicate::Bool(value),
                other if kept.contains(&other) => {}
                other => kept.push(other),
            }
        }
        balanced(kept, op).unwrap_or(Predicate::Bool(neutral))
    }

    fn negate(&self, item: Predicate) -> Predicate {
        match self.truth(item) {
            Predicate::Bool(value) => Predicate::Bool(!value),
            Predicate::Not(inner) => *inner,
            other => Predicate::Not(Box::new(other)),
        }
    }

    fn truth(&self, item: Predicate) -> Predicate {
        match item {
            Predicate::Null => Predicate::Bool(false),
            Predicate::When(branches, fallback) if !self.is_exhausted() => {
                let mut reached = Vec::new();
                let mut options = Vec::new();
                for (condition, value) in branches {
                    let condition = self.truth(condition);
                    let value = self.truth(value);
                    let grants = value == Predicate::Bool(true);
                    let cloned = reached.iter().map(nodes).sum::<usize>()
                        + nodes(&condition)
                        + nodes(&value);
                    if !self.charge(cloned) {
                        return Predicate::Bool(false);
                    }
                    options.push(self.combine(
                        reached.iter().cloned().chain([condition.clone(), value]),
                        "and",
                        true,
                    ));
                    if !grants {
                        reached.push(self.negate(condition));
                    }
                }
                reached.push(self.truth(*fallback));
                options.push(self.combine(reached, "and", true));
                self.combine(options, "or", false)
            }
            Predicate::When(..) => Predicate::Bool(false),
            other => other,
        }
    }

    fn compare(
        &self,
        op: &'static str,
        left: Predicate,
        right: Predicate,
        dialect: Dialect,
    ) -> Translation<Predicate> {
        match (left, right) {
            (Predicate::When(branches, fallback), other)
            | (other, Predicate::When(branches, fallback))
                if matches!(op, "eq" | "ne") =>
            {
                if !self.charge(branches.len().saturating_mul(nodes(&other))) {
                    return unsupported(TOO_MUCH_WORK);
                }
                let branches = branches
                    .into_iter()
                    .map(|(condition, value)| {
                        Ok((condition, self.compare(op, value, other.clone(), dialect)?))
                    })
                    .collect::<Translation<Vec<_>>>()?;
                let fallback = self.compare(op, *fallback, other, dialect)?;
                Ok(self.truth(Predicate::When(branches, Box::new(fallback))))
            }
            (Predicate::When(..), _) | (_, Predicate::When(..)) => {
                unsupported("conditional values can only be compared for equality")
            }
            (Predicate::Null, _) | (_, Predicate::Null) => Ok(Predicate::Bool(false)),
            (Predicate::Bool(expected), item) | (item, Predicate::Bool(expected))
                if matches!(op, "eq" | "ne") && is_boolean(&item) =>
            {
                Ok(if expected == (op == "eq") {
                    self.truth(item)
                } else {
                    self.negate(item)
                })
            }
            (Predicate::Text(left), Predicate::Text(right)) if matches!(op, "eq" | "ne") => {
                let same = match dialect {
                    Dialect::Tableau => left == right,
                    Dialect::Dax => left.to_lowercase() == right.to_lowercase(),
                };
                Ok(Predicate::Bool(same == (op == "eq")))
            }
            (Predicate::Identity, Predicate::Text(name))
            | (Predicate::Text(name), Predicate::Identity)
                if matches!(op, "eq" | "ne") =>
            {
                let user = user_literal(&name);
                Ok(if op == "eq" { user } else { self.negate(user) })
            }
            (left, right) => {
                let kinds = (kind_of(&left), kind_of(&right));
                if kinds.0 == Some("time")
                    || kinds.1 == Some("time")
                    || matches!(kinds, (Some(left), Some(right)) if left != right)
                {
                    return unsupported("comparison between different types");
                }
                let folded = kinds.0.or(kinds.1) == Some("text")
                    && (dialect == Dialect::Dax || mentions(&left) || mentions(&right));
                let side = |item: Predicate| match item {
                    Predicate::Text(text) if folded => Predicate::Text(text.to_lowercase()),
                    Predicate::Call("lower", _) => item,
                    item if folded => Predicate::Call("lower", vec![item]),
                    item => item,
                };
                Ok(Predicate::Binary(
                    op,
                    Box::new(side(left)),
                    Box::new(side(right)),
                ))
            }
        }
    }

    pub fn parse<'a>(
        &'a self,
        source: &str,
        dialect: Dialect,
        fields: &'a dyn FieldResolver,
        depth: usize,
    ) -> Translation<Predicate> {
        let mut parser = Parser {
            tokens: tokenize(source.trim_start().trim_start_matches('='), dialect, self)?,
            at: 0,
            dialect,
            fields,
            depth,
            work: self,
        };
        let result = parser.disjunction()?;
        if parser.at != parser.tokens.len() {
            return unsupported("unsupported syntax in the policy");
        }
        if self.is_exhausted() {
            return unsupported(TOO_MUCH_WORK);
        }
        Ok(result)
    }
}

pub fn nodes(item: &Predicate) -> usize {
    1 + match item {
        Predicate::Not(inner) => nodes(inner),
        Predicate::Binary(_, left, right) => nodes(left) + nodes(right),
        Predicate::Call(_, args) => args.iter().map(nodes).sum(),
        Predicate::When(branches, fallback) => {
            branches
                .iter()
                .map(|(condition, value)| nodes(condition) + nodes(value))
                .sum::<usize>()
                + nodes(fallback)
        }
        _ => 0,
    }
}

pub fn all_of(items: impl IntoIterator<Item = Predicate>) -> Predicate {
    Work::unlimited().combine(items, "and", true)
}

pub fn any_of(items: impl IntoIterator<Item = Predicate>) -> Predicate {
    Work::unlimited().combine(items, "or", false)
}

pub fn negate(item: Predicate) -> Predicate {
    Work::unlimited().negate(item)
}

fn balanced(mut items: Vec<Predicate>, op: &'static str) -> Option<Predicate> {
    while items.len() > 1 {
        let mut next = Vec::with_capacity(items.len().div_ceil(2));
        let mut pending = items.into_iter();
        while let Some(left) = pending.next() {
            next.push(match pending.next() {
                Some(right) => Predicate::Binary(op, Box::new(left), Box::new(right)),
                None => left,
            });
        }
        items = next;
    }
    items.pop()
}

fn is_boolean(item: &Predicate) -> bool {
    match item {
        Predicate::Bool(_)
        | Predicate::Role(_)
        | Predicate::AssignedRole(_)
        | Predicate::Not(_) => true,
        Predicate::Binary(..) => true,
        Predicate::Call(name, _) => *name == "contains",
        Predicate::Field { data_type, .. } => data_type == "boolean",
        Predicate::When(branches, fallback) => {
            branches.iter().all(|(_, value)| is_boolean(value)) && is_boolean(fallback)
        }
        _ => false,
    }
}

fn kind_of(item: &Predicate) -> Option<&'static str> {
    match item {
        Predicate::Text(_)
        | Predicate::Identity
        | Predicate::Call("lower" | "upper" | "trim", _) => Some("text"),
        Predicate::Number(_) => Some("number"),
        Predicate::Field { data_type, .. } => match data_type.as_str() {
            "string" => Some("text"),
            "integer" | "decimal" | "float" => Some("number"),
            "boolean" => Some("boolean"),
            "date" | "datetime" | "time" => Some("time"),
            _ => None,
        },
        item if is_boolean(item) => Some("boolean"),
        _ => None,
    }
}

fn may_hide_nulls(item: &Predicate) -> bool {
    match item {
        Predicate::Null | Predicate::When(..) => true,
        Predicate::Call(name, args) => *name == "contains" || args.iter().any(may_hide_nulls),
        Predicate::Not(inner) => may_hide_nulls(inner),
        Predicate::Binary(_, left, right) => may_hide_nulls(left) || may_hide_nulls(right),
        _ => false,
    }
}

pub fn compare(
    op: &'static str,
    left: Predicate,
    right: Predicate,
    dialect: Dialect,
) -> Translation<Predicate> {
    Work::unlimited().compare(op, left, right, dialect)
}

fn mentions(item: &Predicate) -> bool {
    match item {
        Predicate::Identity => true,
        Predicate::Call(_, args) => args.iter().any(mentions),
        _ => false,
    }
}

pub fn roles_in(item: &Predicate, found: &mut std::collections::BTreeSet<String>) {
    match item {
        Predicate::Role(name) | Predicate::AssignedRole(name) => {
            found.insert(name.clone());
        }
        Predicate::Not(inner) => roles_in(inner, found),
        Predicate::Binary(_, left, right) => {
            roles_in(left, found);
            roles_in(right, found);
        }
        Predicate::Call(_, args) => args.iter().for_each(|arg| roles_in(arg, found)),
        Predicate::When(branches, fallback) => {
            for (condition, value) in branches {
                roles_in(condition, found);
                roles_in(value, found);
            }
            roles_in(fallback, found);
        }
        _ => {}
    }
}

fn excluding_roles(item: &Predicate, grants: bool, found: &mut std::collections::BTreeSet<String>) {
    match item {
        Predicate::Role(_) if grants => {}
        Predicate::Not(inner) => excluding_roles(inner, !grants, found),
        Predicate::Binary("and" | "or", left, right) => {
            excluding_roles(left, grants, found);
            excluding_roles(right, grants, found);
        }
        other => roles_in(other, found),
    }
}

pub fn once_excluded_roles_have_members(item: Predicate) -> Predicate {
    let item = Work::unlimited().truth(item);
    let mut found = std::collections::BTreeSet::new();
    excluding_roles(&item, true, &mut found);
    all_of(found.into_iter().map(Predicate::AssignedRole).chain([item]))
}

pub fn to_expression(item: &Predicate) -> Translation<Value> {
    let mut budget = MAX_NODES;
    let item = Work::unlimited().truth(item.clone());
    if !is_boolean(&item) {
        return unsupported("the policy does not return true or false");
    }
    render(&item, &mut budget)
}

fn render(item: &Predicate, budget: &mut usize) -> Translation<Value> {
    *budget = budget
        .checked_sub(1)
        .ok_or_else(|| Unsupported("the policy is too large".into()))?;
    let node = |kind: &str| {
        json!({
            "children": [], "data_type": "unknown", "distinct": false, "entity": "",
            "kind": kind, "name": "", "op": "", "value": null,
        })
    };
    let mut out;
    match item {
        Predicate::Null | Predicate::When(..) => {
            return unsupported("unresolved conditional value");
        }
        Predicate::Bool(value) => {
            out = node("literal");
            out["value"] = json!(value);
            out["data_type"] = json!("boolean");
        }
        Predicate::Text(value) => {
            out = node("literal");
            out["value"] = json!(value);
            out["data_type"] = json!("string");
        }
        Predicate::Number(raw) => {
            out = node("literal");
            let integer = raw.parse::<i64>().ok();
            out["value"] = match integer {
                Some(value) => json!(value),
                None => raw
                    .parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite())
                    .map(|value| json!(value))
                    .ok_or_else(|| Unsupported("invalid number".into()))?,
            };
            out["data_type"] = json!(if integer.is_some() {
                "integer"
            } else {
                "decimal"
            });
        }
        Predicate::Field {
            entity,
            name,
            data_type,
        } => {
            out = node("field_ref");
            out["entity"] = json!(entity);
            out["name"] = json!(name);
            out["data_type"] = json!(data_type);
        }
        Predicate::Identity => {
            out = node("principal");
            out["name"] = json!("email");
            out["data_type"] = json!("string");
        }
        Predicate::Role(name) => {
            out = node("principal");
            out["name"] = json!(format!("{DATA_ROLE_PREFIX}{name}"));
            out["data_type"] = json!("boolean");
        }
        Predicate::AssignedRole(name) => {
            out = node("principal");
            out["name"] = json!(format!("{ASSIGNED_ROLE_PREFIX}{name}"));
            out["data_type"] = json!("boolean");
        }
        Predicate::Not(inner) => {
            out = node("unary");
            out["op"] = json!("not");
            out["data_type"] = json!("boolean");
            out["children"] = json!([render(inner, budget)?]);
        }
        Predicate::Binary(op, left, right) => {
            out = node("binary");
            out["op"] = json!(op);
            out["data_type"] = json!("boolean");
            out["children"] = json!([render(left, budget)?, render(right, budget)?]);
        }
        Predicate::Call(name, args) => {
            out = node("func");
            out["name"] = json!(name);
            out["data_type"] = json!(if *name == "contains" {
                "boolean"
            } else {
                "string"
            });
            out["children"] = args
                .iter()
                .map(|arg| render(arg, budget))
                .collect::<Translation<Vec<_>>>()?
                .into();
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Text(String),
    Number(String),
    Column(String),
    Table(String),
    Word(String),
    Symbol(&'static str),
}

const SYMBOLS: &[&str] = &[
    "&&", "||", "<>", "!=", "<=", ">=", "==", "=", "<", ">", "(", ")", "{", "}", ",", ";", ".",
];

fn tokenize(source: &str, dialect: Dialect, work: &Work) -> Translation<Vec<Token>> {
    let chars = source.chars().count();
    if chars > MAX_SOURCE_CHARS {
        return unsupported("the policy is too long");
    }
    if !work.charge(chars) {
        return unsupported(TOO_MUCH_WORK);
    }
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    let quoted = |start: usize, close: char| -> Translation<(String, usize)> {
        let mut text = String::new();
        let mut at = start + 1;
        while let Some(&c) = chars.get(at) {
            if c == close {
                if chars.get(at + 1) == Some(&close) {
                    text.push(close);
                    at += 2;
                    continue;
                }
                return Ok((text, at + 1));
            }
            text.push(c);
            at += 1;
        }
        unsupported("unterminated text in the policy")
    };
    while let Some(&c) = chars.get(i) {
        if tokens.len() >= MAX_TOKENS {
            return unsupported("the policy is too long");
        }
        if c.is_whitespace() || c == '\u{feff}' {
            i += 1;
        } else if (c == '/' && chars.get(i + 1) == Some(&'/'))
            || (dialect == Dialect::Dax && c == '-' && chars.get(i + 1) == Some(&'-'))
        {
            while chars.get(i).is_some_and(|c| *c != '\n') {
                i += 1;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            let end = (i + 2..chars.len())
                .find(|&at| chars[at] == '*' && chars.get(at + 1) == Some(&'/'));
            i = end.ok_or_else(|| Unsupported("unterminated comment".into()))? + 2;
        } else if c == '"' {
            let (text, next) = quoted(i, '"')?;
            tokens.push(Token::Text(text));
            i = next;
        } else if c == '\'' {
            let (text, next) = quoted(i, '\'')?;
            tokens.push(match dialect {
                Dialect::Tableau => Token::Text(text),
                Dialect::Dax => Token::Table(text),
            });
            i = next;
        } else if c == '[' {
            let (text, next) = quoted(i, ']')?;
            tokens.push(Token::Column(text));
            i = next;
        } else if c.is_ascii_digit()
            || (matches!(c, '-' | '.') && chars.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let start = i;
            i += 1;
            while chars
                .get(i)
                .is_some_and(|c| c.is_ascii_digit() || *c == '.')
            {
                i += 1;
            }
            tokens.push(Token::Number(chars[start..i].iter().collect()));
        } else if c.is_alphabetic() || c == '_' {
            let start = i;
            while chars
                .get(i)
                .is_some_and(|c| c.is_alphanumeric() || *c == '_')
            {
                i += 1;
            }
            tokens.push(Token::Word(chars[start..i].iter().collect()));
        } else {
            let rest: String = chars[i..chars.len().min(i + 2)].iter().collect();
            let symbol = SYMBOLS
                .iter()
                .find(|symbol| rest.starts_with(**symbol))
                .ok_or_else(|| Unsupported(format!("unsupported operator {c}")))?;
            tokens.push(Token::Symbol(symbol));
            i += symbol.len();
        }
    }
    Ok(tokens)
}

struct Parser<'a> {
    tokens: Vec<Token>,
    at: usize,
    dialect: Dialect,
    fields: &'a dyn FieldResolver,
    depth: usize,
    work: &'a Work,
}

pub fn parse(
    source: &str,
    dialect: Dialect,
    fields: &dyn FieldResolver,
    depth: usize,
) -> Translation<Predicate> {
    Work::unlimited().parse(source, dialect, fields, depth)
}

impl Parser<'_> {
    fn symbol(&mut self, symbol: &str) -> bool {
        let found = matches!(self.tokens.get(self.at), Some(Token::Symbol(s)) if *s == symbol);
        self.at += usize::from(found);
        found
    }

    fn peek_word(&self, word: &str) -> bool {
        matches!(self.tokens.get(self.at), Some(Token::Word(w)) if w.eq_ignore_ascii_case(word))
            && !matches!(self.tokens.get(self.at + 1), Some(Token::Symbol("(")) if self.dialect == Dialect::Dax && !word.eq_ignore_ascii_case("in"))
    }

    fn word(&mut self, word: &str) -> bool {
        let found = self.peek_word(word);
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, symbol: &str) -> Translation<()> {
        if self.symbol(symbol) {
            Ok(())
        } else {
            unsupported(format!("expected {symbol} in the policy"))
        }
    }

    fn nested<T>(&mut self, run: impl FnOnce(&mut Self) -> Translation<T>) -> Translation<T> {
        if self.depth >= MAX_DEPTH {
            return unsupported("the policy is nested too deeply");
        }
        self.depth += 1;
        let result = run(self);
        self.depth -= 1;
        result
    }

    fn disjunction(&mut self) -> Translation<Predicate> {
        let first = self.conjunction()?;
        let mut items = vec![first];
        while self.symbol("||") || (self.dialect == Dialect::Tableau && self.word("or")) {
            items.push(self.conjunction()?);
        }
        self.joined(items, "or", false)
    }

    fn conjunction(&mut self) -> Translation<Predicate> {
        let first = self.negation()?;
        let mut items = vec![first];
        while self.symbol("&&") || (self.dialect == Dialect::Tableau && self.word("and")) {
            items.push(self.negation()?);
        }
        self.joined(items, "and", true)
    }

    fn joined(
        &self,
        mut items: Vec<Predicate>,
        op: &'static str,
        neutral: bool,
    ) -> Translation<Predicate> {
        if items.len() == 1 {
            return Ok(items.remove(0));
        }
        if !items.iter().all(is_boolean) {
            return unsupported("a logical operator is applied to a value");
        }
        Ok(self.work.combine(items, op, neutral))
    }

    fn negation(&mut self) -> Translation<Predicate> {
        if self.word("not") {
            return self.nested(|parser| {
                let item = parser.negation()?;
                if !is_boolean(&item) {
                    return unsupported("NOT is applied to a value");
                }
                parser.negated(item)
            });
        }
        self.comparison()
    }

    fn comparison(&mut self) -> Translation<Predicate> {
        let left = self.operand()?;
        if self.word("in") {
            return self.membership(left);
        }
        if self.peek_word("not")
            && matches!(self.tokens.get(self.at + 1), Some(Token::Word(w)) if w.eq_ignore_ascii_case("in"))
        {
            self.at += 2;
            let listed = self.membership(left)?;
            return self.negated(listed);
        }
        let op = match self.tokens.get(self.at) {
            Some(Token::Symbol("=")) => "eq",
            Some(Token::Symbol("==")) => "eq",
            Some(Token::Symbol("<>" | "!=")) => "ne",
            Some(Token::Symbol("<")) => "lt",
            Some(Token::Symbol("<=")) => "le",
            Some(Token::Symbol(">")) => "gt",
            Some(Token::Symbol(">=")) => "ge",
            _ => return Ok(left),
        };
        self.at += 1;
        let right = self.operand()?;
        self.work.compare(op, left, right, self.dialect)
    }

    fn negated(&self, item: Predicate) -> Translation<Predicate> {
        if self.dialect == Dialect::Tableau && may_hide_nulls(&item) {
            return unsupported("NOT over a condition that can be empty");
        }
        Ok(self.work.negate(item))
    }

    fn membership(&mut self, item: Predicate) -> Translation<Predicate> {
        let close = if self.symbol("{") {
            "}"
        } else {
            self.expect("(")?;
            ")"
        };
        let mut options = Vec::new();
        loop {
            let value = self.operand()?;
            if !matches!(
                value,
                Predicate::Text(_)
                    | Predicate::Number(_)
                    | Predicate::Bool(_)
                    | Predicate::Identity
                    | Predicate::Call("lower" | "upper", _)
            ) {
                return unsupported("lists can only contain values");
            }
            if !self.work.charge(nodes(&item)) {
                return unsupported(TOO_MUCH_WORK);
            }
            options.push(self.work.compare("eq", item.clone(), value, self.dialect)?);
            if !self.symbol(",") {
                break;
            }
        }
        self.expect(close)?;
        Ok(self.work.combine(options, "or", false))
    }

    fn operand(&mut self) -> Translation<Predicate> {
        let token = self
            .tokens
            .get(self.at)
            .cloned()
            .ok_or_else(|| Unsupported("the policy is incomplete".into()))?;
        self.at += 1;
        match token {
            Token::Text(text) => Ok(Predicate::Text(text)),
            Token::Number(raw) => Ok(Predicate::Number(raw)),
            Token::Symbol("(") => self.nested(|parser| {
                let item = parser.disjunction()?;
                parser.expect(")")?;
                Ok(item)
            }),
            Token::Column(name) => {
                if self.dialect == Dialect::Tableau && self.symbol(".") {
                    let Some(Token::Column(field)) = self.tokens.get(self.at).cloned() else {
                        return unsupported("incomplete field reference");
                    };
                    self.at += 1;
                    return self.fields.resolve(Some(&name), &field, self.depth);
                }
                self.fields.resolve(None, &name, self.depth)
            }
            Token::Table(table) => self.column_of(&table),
            Token::Word(word) => self.named(&word),
            Token::Symbol(symbol) => unsupported(format!("unexpected {symbol} in the policy")),
        }
    }

    fn column_of(&mut self, table: &str) -> Translation<Predicate> {
        let Some(Token::Column(name)) = self.tokens.get(self.at).cloned() else {
            return unsupported("tables can only be used through their columns");
        };
        self.at += 1;
        self.fields.resolve(Some(table), &name, self.depth)
    }

    fn named(&mut self, word: &str) -> Translation<Predicate> {
        let upper = word.to_uppercase();
        if !self.symbol("(") {
            return match (self.dialect, upper.as_str()) {
                (_, "TRUE") => Ok(Predicate::Bool(true)),
                (_, "FALSE") => Ok(Predicate::Bool(false)),
                (Dialect::Tableau, "NULL") => Ok(Predicate::Null),
                (Dialect::Tableau, "IF") => self.nested(Self::conditional),
                (Dialect::Tableau, "CASE") => self.nested(Self::case),
                (Dialect::Dax, _) if matches!(self.tokens.get(self.at), Some(Token::Column(_))) => {
                    self.column_of(word)
                }
                _ => unsupported(format!("{word} is not supported in a policy")),
            };
        }
        if self.dialect == Dialect::Tableau && upper == "IF" {
            self.at -= 1;
            return self.nested(Self::conditional);
        }
        let mut args = Vec::new();
        if !self.symbol(")") {
            loop {
                let item = self.nested(Self::disjunction)?;
                args.push(item);
                if !self.symbol(",") {
                    break;
                }
            }
            self.expect(")")?;
        }
        self.call(&upper, args)
    }

    fn call(&self, name: &str, mut args: Vec<Predicate>) -> Translation<Predicate> {
        let boolean = |args: &[Predicate]| args.iter().all(is_boolean);
        let tableau = self.dialect == Dialect::Tableau;
        match (name, args.len()) {
            ("TRUE", 0) => Ok(Predicate::Bool(true)),
            ("FALSE", 0) => Ok(Predicate::Bool(false)),
            ("USERNAME", 0) => Ok(Predicate::Identity),
            ("USERPRINCIPALNAME", 0) if !tableau => Ok(Predicate::Identity),
            ("ISCURRENTUSER" | "ISUSERNAME", 1) if tableau => match args.remove(0) {
                Predicate::Text(user) => Ok(user_literal(&user)),
                item => self
                    .work
                    .compare("eq", item, Predicate::Identity, self.dialect),
            },
            ("ISMEMBEROF", 1) if tableau => match args.remove(0) {
                Predicate::Text(group) if !group.trim().is_empty() => {
                    Ok(Predicate::Role(group.trim().to_owned()))
                }
                _ => unsupported("ISMEMBEROF needs a group name"),
            },
            ("AND", 2) if !tableau && boolean(&args) => Ok(self.work.combine(args, "and", true)),
            ("OR", 2) if !tableau && boolean(&args) => Ok(self.work.combine(args, "or", false)),
            ("NOT", 1) if boolean(&args) => self.negated(args.remove(0)),
            ("IF", 2 | 3) if !tableau => {
                let fallback = if args.len() == 3 {
                    args.remove(2)
                } else {
                    Predicate::Null
                };
                let value = args.remove(1);
                Ok(Predicate::When(
                    vec![(args.remove(0), value)],
                    Box::new(fallback),
                ))
            }
            ("IIF", 3) if tableau => {
                let fallback = args.remove(2);
                let value = args.remove(1);
                Ok(Predicate::When(
                    vec![(args.remove(0), value)],
                    Box::new(fallback),
                ))
            }
            ("LOWER", 1) => text_call("lower", args),
            ("UPPER", 1) => text_call("upper", args),
            ("TRIM", 1) if tableau => text_call("trim", args),
            ("CONTAINS", 2) if tableau => {
                let folded = args.iter().any(mentions);
                Ok(Predicate::Call(
                    "contains",
                    args.into_iter()
                        .map(|arg| fold(arg, folded))
                        .collect::<Translation<_>>()?,
                ))
            }
            ("CONTAINSSTRING", 2)
                if !tableau
                    && !matches!(&args[1], Predicate::Text(text) if text.contains(['?', '*'])) =>
            {
                Ok(Predicate::Call(
                    "contains",
                    args.into_iter()
                        .map(|arg| fold(arg, true))
                        .collect::<Translation<_>>()?,
                ))
            }
            _ => unsupported(format!("{name} is not supported in a policy")),
        }
    }

    fn conditional(&mut self) -> Translation<Predicate> {
        let mut branches = Vec::new();
        loop {
            let condition = self.nested(Self::disjunction)?;
            if !self.word("then") {
                return unsupported("IF needs THEN");
            }
            branches.push((condition, self.nested(Self::disjunction)?));
            if self.word("elseif") {
                continue;
            }
            return self.closed(branches);
        }
    }

    fn case(&mut self) -> Translation<Predicate> {
        let subject = self.nested(Self::operand)?;
        let mut branches = Vec::new();
        while self.word("when") {
            let value = self.nested(Self::operand)?;
            if !self.word("then") {
                return unsupported("CASE needs THEN");
            }
            if !self.work.charge(nodes(&subject)) {
                return unsupported(TOO_MUCH_WORK);
            }
            branches.push((
                self.work
                    .compare("eq", subject.clone(), value, self.dialect)?,
                self.nested(Self::disjunction)?,
            ));
        }
        self.closed(branches)
    }

    fn closed(&mut self, branches: Vec<(Predicate, Predicate)>) -> Translation<Predicate> {
        let fallback = if self.word("else") {
            self.nested(Self::disjunction)?
        } else {
            Predicate::Null
        };
        if !self.word("end") || branches.is_empty() {
            return unsupported("the conditional is incomplete");
        }
        Ok(Predicate::When(branches, Box::new(fallback)))
    }
}

fn text_call(name: &'static str, args: Vec<Predicate>) -> Translation<Predicate> {
    if args.iter().any(is_boolean) || args.iter().any(|a| matches!(a, Predicate::When(..))) {
        return unsupported("text functions need text");
    }
    Ok(Predicate::Call(name, args))
}

fn fold(item: Predicate, folded: bool) -> Translation<Predicate> {
    match item {
        Predicate::Text(text) if folded => Ok(Predicate::Text(text.to_lowercase())),
        Predicate::Call("lower", _) => Ok(item),
        Predicate::Text(_) => Ok(item),
        item if folded => text_call("lower", vec![item]),
        item => Ok(item),
    }
}
