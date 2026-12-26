use super::value::{self, Binary, Function, Interval, Scalar};
use super::{BYTES, CELLS, Source};
use regex::Regex;
use serde_json::Value;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

const DEPTH: usize = 64;
const TOKENS: usize = 4096;
const COLUMNS: usize = 256;

static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"//[^\r\n]*|--[^\r\n]*|/\*(?s:.*?)\*/|"(?:[^"]|"")*"|'(?:[^'\r\n]|'')+'|\[(?:[^\]\r\n]|\]\])+\]|[A-Za-z_][A-Za-z_0-9]*|[0-9]+(?:\.[0-9]+)?|&&|\|\||<=|>=|<>|[-=<>&+*/(),]"#,
    )
    .unwrap()
});

#[derive(Clone)]
enum Op {
    Constant(Scalar),
    Date,
    Today,
    Variable(usize),
    If,
    Sign(bool),
    Binary(Binary),
    Call(Function),
}

#[derive(Clone)]
struct Node {
    op: Op,
    args: Vec<Node>,
    height: usize,
}

struct Context<'a> {
    today: Option<&'a Scalar>,
    date: Option<&'a Scalar>,
    variables: &'a [Scalar],
}

impl Node {
    fn new(op: Op, args: Vec<Self>) -> Option<Self> {
        let height = args.iter().map(|node| node.height).max().unwrap_or(0) + 1;
        (height <= DEPTH).then_some(Self { op, args, height })
    }

    fn eval(&self, context: &Context, budget: &mut usize) -> Option<Scalar> {
        let result = match &self.op {
            Op::Constant(value) => value.clone(),
            Op::Date => context.date?.clone(),
            Op::Today => context.today?.clone(),
            Op::Variable(slot) => context.variables.get(*slot)?.clone(),
            Op::If => {
                let Scalar::Bool(condition) = self.args[0].eval(context, budget)? else {
                    return None;
                };
                match self.args.get(if condition { 1 } else { 2 }) {
                    Some(branch) => branch.eval(context, budget)?,
                    None => Scalar::Blank,
                }
            }
            Op::Sign(negative) => value::signed(*negative, &self.args[0].eval(context, budget)?)?,
            Op::Binary(op @ (Binary::And | Binary::Or)) => {
                let Scalar::Bool(left) = self.args[0].eval(context, budget)? else {
                    return None;
                };
                if left == (*op == Binary::Or) {
                    Scalar::Bool(left)
                } else {
                    let Scalar::Bool(right) = self.args[1].eval(context, budget)? else {
                        return None;
                    };
                    Scalar::Bool(right)
                }
            }
            Op::Binary(op) => {
                let left = self.args[0].eval(context, budget)?;
                let right = self.args[1].eval(context, budget)?;
                value::binary(*op, &left, &right)?
            }
            Op::Call(function) => {
                let args = self
                    .args
                    .iter()
                    .map(|node| node.eval(context, budget))
                    .collect::<Option<Vec<_>>>()?;
                function.apply(&args)?
            }
        };
        let cost = match &result {
            Scalar::Text(text) => 1 + text.len() / 64,
            _ => 1,
        };
        *budget = budget.checked_sub(cost)?;
        Some(result)
    }
}

#[derive(Clone)]
pub struct Table {
    start: i64,
    end: i64,
    outer: Vec<Scalar>,
    bindings: Vec<Node>,
    columns: Vec<(String, Node)>,
}

impl Table {
    pub fn names(&self) -> Vec<String> {
        std::iter::once("Date".to_owned())
            .chain(self.columns.iter().map(|(name, _)| name.clone()))
            .collect()
    }

    pub fn rows(
        &self,
        today: Option<&Scalar>,
        max_rows: usize,
        budget: &mut usize,
    ) -> Option<Vec<Vec<Value>>> {
        let count = usize::try_from(self.end - self.start + 1).ok()?;
        if count > max_rows || count.checked_mul(self.columns.len() + 1)? > CELLS {
            return None;
        }
        let mut variables = self.outer.clone();
        let mut kinds: Vec<Option<u8>> = vec![None; self.columns.len()];
        let mut remaining = BYTES;
        let mut rows = Vec::with_capacity(count);
        for serial in self.start..=self.end {
            let date = Scalar::Date(serial as f64);
            variables.truncate(self.outer.len());
            for binding in &self.bindings {
                let context = Context {
                    today,
                    date: Some(&date),
                    variables: &variables,
                };
                let value = binding.eval(&context, budget)?;
                variables.push(value);
            }
            let context = Context {
                today,
                date: Some(&date),
                variables: &variables,
            };
            let mut row = Vec::with_capacity(self.columns.len() + 1);
            row.push(date.clone().json()?);
            for ((_, node), expected) in self.columns.iter().zip(&mut kinds) {
                let value = node.eval(&context, budget)?;
                if let Some(kind) = value.kind()
                    && *expected.get_or_insert(kind) != kind
                {
                    return None;
                }
                if let Scalar::Text(text) = &value {
                    remaining = remaining.checked_sub(text.len())?;
                }
                row.push(value.json()?);
            }
            rows.push(row);
        }
        Some(rows)
    }
}

fn is_word(token: &str) -> bool {
    token.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
}

fn quoted(token: &str) -> Option<String> {
    let inner = token.strip_prefix('"')?.strip_suffix('"')?;
    Some(inner.replace("\"\"", "\""))
}

fn bracketed(token: &str) -> Option<String> {
    let inner = token.strip_prefix('[')?.strip_suffix(']')?;
    Some(inner.replace("]]", "]"))
}

fn operator(token: &str) -> Option<(Binary, u8)> {
    Some(match token {
        "||" => (Binary::Or, 1),
        "&&" => (Binary::And, 2),
        "=" => (Binary::Equal, 3),
        "<>" => (Binary::NotEqual, 3),
        "<" => (Binary::Less, 3),
        "<=" => (Binary::LessEqual, 3),
        ">" => (Binary::Greater, 3),
        ">=" => (Binary::GreaterEqual, 3),
        "&" => (Binary::Concat, 4),
        "+" => (Binary::Add, 5),
        "-" => (Binary::Subtract, 5),
        "*" => (Binary::Multiply, 6),
        "/" => (Binary::Divide, 6),
        _ => return None,
    })
}

fn extremes(source: &Source, index: usize) -> Option<(Scalar, Scalar)> {
    let mut range: Option<(Scalar, Scalar)> = None;
    for row in &source.rows {
        let value = match row.get(index)? {
            Value::Null => continue,
            Value::String(raw) => value::parse_date(raw)?,
            Value::Number(number) => Scalar::Int(number.as_i64()?),
            _ => return None,
        };
        range = Some(match range {
            None => (value.clone(), value),
            Some((low, high)) => {
                if value::order(&value, &low)?.is_lt() {
                    (value, high)
                } else if value::order(&value, &high)?.is_gt() {
                    (low, value)
                } else {
                    (low, high)
                }
            }
        });
    }
    Some(range.unwrap_or((Scalar::Blank, Scalar::Blank)))
}

struct Parser<'a> {
    tokens: Vec<&'a str>,
    position: usize,
    source: &'a Source,
    today: Option<&'a Scalar>,
    budget: &'a mut usize,
    extremes: HashMap<usize, (Scalar, Scalar)>,
    names: Vec<String>,
    variables: Vec<Scalar>,
    tables: Vec<(String, Table)>,
    in_row: bool,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.tokens.get(self.position).copied()
    }

    fn next(&mut self) -> Option<&'a str> {
        let token = self.peek()?;
        self.position += 1;
        Some(token)
    }

    fn take(&mut self, expected: &str) -> bool {
        let found = self
            .peek()
            .is_some_and(|token| token.eq_ignore_ascii_case(expected));
        self.position += usize::from(found);
        found
    }

    fn require(&mut self, expected: &str) -> Option<()> {
        self.take(expected).then_some(())
    }

    fn at_call(&self, name: &str) -> bool {
        self.peek()
            .is_some_and(|token| token.eq_ignore_ascii_case(name))
            && self.tokens.get(self.position + 1) == Some(&"(")
    }

    fn open_call(&mut self, name: &str) -> bool {
        let found = self.at_call(name);
        if found {
            self.position += 2;
        }
        found
    }

    fn variable_name(&mut self) -> Option<String> {
        let name = self.next()?;
        let taken = ["VAR", "RETURN", self.source.table.as_str()]
            .into_iter()
            .chain(self.names.iter().map(String::as_str))
            .chain(self.tables.iter().map(|(table, _)| table.as_str()))
            .any(|other| other.eq_ignore_ascii_case(name));
        (is_word(name) && !taken).then(|| name.to_owned())
    }

    fn constant(&mut self, node: &Node) -> Option<Scalar> {
        let context = Context {
            today: self.today,
            date: None,
            variables: &self.variables,
        };
        node.eval(&context, self.budget)
    }

    fn table_variable(&self) -> Option<&Table> {
        let name = self.peek()?;
        self.tables
            .iter()
            .find(|(table, _)| table.eq_ignore_ascii_case(name))
            .map(|(_, table)| table)
    }

    fn at_table(&self) -> bool {
        self.table_variable().is_some()
            || ["CALENDAR", "GENERATE", "ADDCOLUMNS"]
                .iter()
                .any(|name| self.at_call(name))
    }

    fn program(&mut self) -> Option<Table> {
        let mut declared = false;
        while self.take("VAR") {
            declared = true;
            let name = self.variable_name()?;
            self.require("=")?;
            if self.at_table() {
                let table = self.table()?;
                self.tables.push((name, table));
            } else {
                let node = self.scalar(0, 0)?;
                let value = self.constant(&node)?;
                self.names.push(name);
                self.variables.push(value);
            }
        }
        if declared {
            self.require("RETURN")?;
        }
        let table = self.table()?;
        self.peek().is_none().then_some(table)
    }

    fn table(&mut self) -> Option<Table> {
        let generate = self.open_call("GENERATE");
        if !generate && !self.open_call("ADDCOLUMNS") {
            if let Some(table) = self.table_variable().cloned() {
                self.position += 1;
                return Some(table);
            }
            return self.calendar();
        }
        let mut table = self.calendar()?;
        self.require(",")?;
        table.outer = self.variables.clone();
        self.in_row = true;
        if generate {
            let outer = self.names.len();
            while self.take("VAR") {
                let name = self.variable_name()?;
                self.require("=")?;
                table.bindings.push(self.scalar(0, 0)?);
                self.names.push(name);
            }
            if !table.bindings.is_empty() {
                self.require("RETURN")?;
            }
            self.require("ROW")?;
            self.require("(")?;
            table.columns = self.columns()?;
            self.require(")")?;
            self.names.truncate(outer);
        } else {
            table.columns = self.columns()?;
        }
        self.in_row = false;
        Some(table)
    }

    fn calendar(&mut self) -> Option<Table> {
        if !self.open_call("CALENDAR") {
            let table = self.table_variable()?.clone();
            self.position += 1;
            return table.columns.is_empty().then_some(table);
        }
        let start = self.bound()?;
        self.require(",")?;
        let end = self.bound()?;
        self.require(")")?;
        (start <= end).then_some(Table {
            start,
            end,
            outer: Vec::new(),
            bindings: Vec::new(),
            columns: Vec::new(),
        })
    }

    fn bound(&mut self) -> Option<i64> {
        let node = self.scalar(0, 0)?;
        match self.constant(&node)? {
            Scalar::Date(serial) if serial.fract() == 0.0 => Some(serial as i64),
            _ => None,
        }
    }

    fn columns(&mut self) -> Option<Vec<(String, Node)>> {
        let mut used = HashSet::from(["date".to_owned()]);
        let mut columns = Vec::new();
        loop {
            let name = quoted(self.next()?)?;
            if name.trim() != name
                || name.is_empty()
                || name.len() > 256
                || name.contains(|c: char| c.is_control() || c == '[' || c == ']')
                || !used.insert(name.to_lowercase())
                || columns.len() >= COLUMNS
            {
                return None;
            }
            self.require(",")?;
            columns.push((name, self.scalar(0, 0)?));
            if self.take(")") {
                return Some(columns);
            }
            self.require(",")?;
        }
    }

    fn scalar(&mut self, depth: usize, minimum: u8) -> Option<Node> {
        let mut left = self.operand(depth)?;
        while let Some((op, priority)) = self.peek().and_then(operator)
            && priority >= minimum
        {
            self.position += 1;
            let right = self.scalar(depth + 1, priority + 1)?;
            left = Node::new(Op::Binary(op), vec![left, right])?;
        }
        Some(left)
    }

    fn operand(&mut self, depth: usize) -> Option<Node> {
        if depth >= DEPTH {
            return None;
        }
        let token = self.next()?;
        let op = match token.as_bytes()[0] {
            b'(' => {
                let node = self.scalar(depth + 1, 0)?;
                self.require(")")?;
                return Some(node);
            }
            sign @ (b'+' | b'-') => {
                let node = self.operand(depth + 1)?;
                return Node::new(Op::Sign(sign == b'-'), vec![node]);
            }
            b'"' => {
                let text = quoted(token)?;
                if text.len() > value::TEXT {
                    return None;
                }
                Op::Constant(Scalar::Text(text))
            }
            b'0'..=b'9' if token.contains('.') => {
                let number = token.parse::<f64>().ok()?;
                if !number.is_finite() {
                    return None;
                }
                Op::Constant(Scalar::Real(number))
            }
            b'0'..=b'9' => Op::Constant(Scalar::Int(token.parse().ok()?)),
            b'[' => {
                if !self.in_row || !bracketed(token)?.eq_ignore_ascii_case("Date") {
                    return None;
                }
                Op::Date
            }
            _ if !is_word(token) => return None,
            _ if self.take("(") => return self.call(token, depth),
            _ => Op::Variable(
                self.names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(token))?,
            ),
        };
        Node::new(op, Vec::new())
    }

    fn call(&mut self, name: &str, depth: usize) -> Option<Node> {
        let name = name.to_ascii_uppercase();
        if name == "MIN" || name == "MAX" {
            return self.aggregate(name == "MAX");
        }
        let mut args = Vec::new();
        let mut interval = None;
        if !self.take(")") {
            loop {
                if name == "DATEDIFF" && args.len() == 2 {
                    interval = Some(match self.next()?.to_ascii_uppercase().as_str() {
                        "DAY" => Interval::Day,
                        "MONTH" => Interval::Month,
                        "QUARTER" => Interval::Quarter,
                        "YEAR" => Interval::Year,
                        _ => return None,
                    });
                    self.require(")")?;
                    break;
                }
                args.push(self.scalar(depth + 1, 0)?);
                if self.take(")") {
                    break;
                }
                self.require(",")?;
            }
        }
        if matches!(name.as_str(), "WEEKDAY" | "WEEKNUM" | "LEFT" | "RIGHT") && args.len() == 1 {
            args.push(Node::new(Op::Constant(Scalar::Int(1)), Vec::new())?);
        }
        let op = match (name.as_str(), args.len()) {
            ("TODAY", 0) => Op::Today,
            ("TRUE", 0) => Op::Constant(Scalar::Bool(true)),
            ("FALSE", 0) => Op::Constant(Scalar::Bool(false)),
            ("IF", 2 | 3) => Op::If,
            ("BLANK", 0) => Op::Call(Function::Blank),
            ("ISBLANK", 1) => Op::Call(Function::IsBlank),
            ("DATE", 3) => Op::Call(Function::Date),
            ("YEAR", 1) => Op::Call(Function::Year),
            ("QUARTER", 1) => Op::Call(Function::Quarter),
            ("MONTH", 1) => Op::Call(Function::Month),
            ("DAY", 1) => Op::Call(Function::Day),
            ("WEEKDAY", 2) => Op::Call(Function::Weekday),
            ("WEEKNUM", 2) => Op::Call(Function::Weeknum),
            ("DATEDIFF", 2) => Op::Call(Function::Difference(interval?)),
            ("FORMAT", 2) => Op::Call(Function::Format),
            ("LEFT", 2) => Op::Call(Function::Left),
            ("RIGHT", 2) => Op::Call(Function::Right),
            ("ROUNDDOWN", 2) => Op::Call(Function::RoundDown),
            ("INT", 1) => Op::Call(Function::Int),
            _ => return None,
        };
        Node::new(op, args)
    }

    fn aggregate(&mut self, maximum: bool) -> Option<Node> {
        let token = self.next()?;
        let table = match token.strip_prefix('\'') {
            Some(rest) => rest.strip_suffix('\'')?.replace("''", "'"),
            None if is_word(token) => token.to_owned(),
            None => return None,
        };
        let column = bracketed(self.next()?)?;
        self.require(")")?;
        let source = self.source;
        if !table.eq_ignore_ascii_case(&source.table) {
            return None;
        }
        let index = source
            .columns
            .iter()
            .position(|name| name.eq_ignore_ascii_case(&column))?;
        let (low, high) = match self.extremes.entry(index) {
            Entry::Occupied(found) => found.into_mut(),
            Entry::Vacant(slot) => slot.insert(extremes(source, index)?),
        };
        let value = if maximum { high } else { low };
        Node::new(Op::Constant(value.clone()), Vec::new())
    }
}

pub fn parse(
    expression: &str,
    source: &Source,
    today: Option<&Scalar>,
    budget: &mut usize,
) -> Option<Table> {
    if expression.len() > 65_536 {
        return None;
    }
    let mut tokens = Vec::new();
    let mut end = 0;
    for found in TOKEN.find_iter(expression) {
        if !expression[end..found.start()].trim().is_empty() || tokens.len() >= TOKENS {
            return None;
        }
        end = found.end();
        let token = found.as_str();
        if !["//", "--", "/*"]
            .iter()
            .any(|mark| token.starts_with(mark))
        {
            tokens.push(token);
        }
    }
    if !expression[end..].trim().is_empty() {
        return None;
    }
    Parser {
        tokens,
        position: 0,
        source,
        today,
        budget,
        extremes: HashMap::new(),
        names: Vec::new(),
        variables: Vec::new(),
        tables: Vec::new(),
        in_row: false,
    }
    .program()
}
