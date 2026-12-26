use super::value::{
    Arithmetic, Comparison, Outcome, Pattern, Scalar, Unit, Unsupported, arithmetic, calendar_day,
    compare, concatenate, divide, moved, period,
};
use chrono::{Datelike, NaiveDateTime, NaiveTime};
use std::collections::HashMap;

const FORMULA_BYTES: usize = 16384;
const TOKENS: usize = 2048;
const PARSE_DEPTH: usize = 64;
const TREE_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug)]
enum Operator {
    Or,
    And,
    Compare(Comparison),
    Concatenate,
    Arithmetic(Arithmetic),
}

#[derive(Clone, Copy, Debug)]
enum Function {
    If,
    IsBlank,
    Coalesce,
    Divide,
    Absolute,
    Floor,
    Truncate,
    Round,
    Trim,
    Left,
    Right,
    Middle,
    Length,
    Upper,
    Lower,
    Substitute,
    Switch,
    Date,
    MonthEnd,
    MonthShift,
    Year,
    Quarter,
    Month,
    Day,
}

#[derive(Debug)]
enum Expr {
    Literal(Scalar),
    Column(usize),
    Negate(Box<Expr>),
    Not(Box<Expr>),
    Binary(Operator, Box<Expr>, Box<Expr>),
    DateDiff(Unit, Box<Expr>, Box<Expr>),
    Format(Box<Expr>, Pattern),
    Call(Function, Vec<Expr>),
}

#[derive(Debug, PartialEq)]
enum Token {
    Number(Scalar),
    Text(String),
    Table(String),
    Column(String),
    Name(String),
    Symbol(&'static str),
}

pub struct Catalog {
    table: String,
    columns: HashMap<String, usize>,
    today: Option<NaiveDateTime>,
}

#[derive(Debug)]
pub struct Formula {
    expression: Expr,
    pub references: Vec<usize>,
    pub cost: usize,
}

struct Tree {
    expression: Expr,
    height: usize,
}

struct Parser<'a> {
    catalog: &'a Catalog,
    tokens: Vec<Token>,
    at: usize,
    depth: usize,
    references: Vec<usize>,
}

impl Catalog {
    pub fn new<'a>(
        table: &str,
        columns: impl Iterator<Item = &'a str>,
        today: Option<NaiveDateTime>,
    ) -> Outcome<Self> {
        let mut indexed = HashMap::new();
        for (index, name) in columns.enumerate() {
            if name.is_empty() || indexed.insert(name.to_lowercase(), index).is_some() {
                return Err(Unsupported);
            }
        }
        Ok(Self {
            table: table.to_lowercase(),
            columns: indexed,
            today,
        })
    }
}

fn delimited(characters: &[char], at: &mut usize, end: char) -> Outcome<String> {
    let mut output = String::new();
    *at += 1;
    loop {
        let character = *characters.get(*at).ok_or(Unsupported)?;
        *at += 1;
        if character == end {
            if characters.get(*at) != Some(&end) {
                return Ok(output);
            }
            *at += 1;
        }
        output.push(character);
    }
}

fn span(characters: &[char], at: &mut usize, accepts: impl Fn(char) -> bool) -> String {
    let start = *at;
    while characters
        .get(*at)
        .is_some_and(|character| accepts(*character))
    {
        *at += 1;
    }
    characters[start..*at].iter().collect()
}

fn word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

fn number(text: &str) -> Outcome<Scalar> {
    if !text
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return Err(Unsupported);
    }
    if text.contains('.') {
        text.parse().map(Scalar::Real).map_err(|_| Unsupported)
    } else {
        text.parse().map(Scalar::Integer).map_err(|_| Unsupported)
    }
}

fn symbol(characters: &[char], at: &mut usize) -> Outcome<&'static str> {
    let found = [
        "<>", "<=", ">=", "==", "&&", "||", "+", "-", "*", "/", "&", "=", "<", ">", "(", ")", ",",
    ]
    .into_iter()
    .find(|symbol| {
        symbol
            .chars()
            .enumerate()
            .all(|(offset, character)| characters.get(*at + offset) == Some(&character))
    })
    .ok_or(Unsupported)?;
    *at += found.len();
    Ok(found)
}

fn tokenize(text: &str) -> Outcome<Vec<Token>> {
    if text.len() > FORMULA_BYTES {
        return Err(Unsupported);
    }
    let characters: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut at = 0;
    while let Some(&current) = characters.get(at) {
        let next = characters.get(at + 1).copied();
        if current.is_whitespace() {
            at += 1;
            continue;
        }
        if matches!((current, next), ('/', Some('/')) | ('-', Some('-'))) {
            span(&characters, &mut at, |character| {
                !matches!(character, '\n' | '\r')
            });
            continue;
        }
        if (current, next) == ('/', Some('*')) {
            at += 2;
            while characters.get(at..at + 2).ok_or(Unsupported)? != ['*', '/'] {
                at += 1;
            }
            at += 2;
            continue;
        }
        let token = match current {
            '"' => Token::Text(delimited(&characters, &mut at, '"')?),
            '\'' => Token::Table(delimited(&characters, &mut at, '\'')?),
            '[' => Token::Column(delimited(&characters, &mut at, ']')?),
            '0'..='9' | '.' => Token::Number(number(&span(&characters, &mut at, |character| {
                word(character) || character == '.'
            }))?),
            _ if word(current) => Token::Name(span(&characters, &mut at, word)),
            _ => Token::Symbol(symbol(&characters, &mut at)?),
        };
        if tokens.len() >= TOKENS {
            return Err(Unsupported);
        }
        tokens.push(token);
    }
    Ok(tokens)
}

fn binary_operator(symbol: &str) -> Option<(u8, Operator)> {
    Some(match symbol {
        "||" => (1, Operator::Or),
        "&&" => (2, Operator::And),
        "=" => (3, Operator::Compare(Comparison::Equal)),
        "==" => (3, Operator::Compare(Comparison::Same)),
        "<>" => (3, Operator::Compare(Comparison::NotEqual)),
        "<" => (3, Operator::Compare(Comparison::Less)),
        "<=" => (3, Operator::Compare(Comparison::LessEqual)),
        ">" => (3, Operator::Compare(Comparison::Greater)),
        ">=" => (3, Operator::Compare(Comparison::GreaterEqual)),
        "&" => (4, Operator::Concatenate),
        "+" => (5, Operator::Arithmetic(Arithmetic::Add)),
        "-" => (5, Operator::Arithmetic(Arithmetic::Subtract)),
        "*" => (6, Operator::Arithmetic(Arithmetic::Multiply)),
        "/" => (6, Operator::Arithmetic(Arithmetic::Divide)),
        _ => return None,
    })
}

impl Tree {
    fn leaf(expression: Expr) -> Self {
        Self {
            expression,
            height: 1,
        }
    }

    fn grow(expression: Expr, below: usize) -> Outcome<Self> {
        if below >= TREE_DEPTH {
            return Err(Unsupported);
        }
        Ok(Self {
            expression,
            height: below + 1,
        })
    }
}

impl Parser<'_> {
    fn accept(&mut self, symbol: &'static str) -> bool {
        let found = self.tokens.get(self.at) == Some(&Token::Symbol(symbol));
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, symbol: &'static str) -> Outcome<()> {
        if self.accept(symbol) {
            Ok(())
        } else {
            Err(Unsupported)
        }
    }

    fn expression(&mut self, floor: u8) -> Outcome<Tree> {
        self.depth += 1;
        if self.depth > PARSE_DEPTH {
            return Err(Unsupported);
        }
        let mut left = self.operand()?;
        while let Some(Token::Symbol(symbol)) = self.tokens.get(self.at) {
            let Some((rank, operator)) = binary_operator(symbol) else {
                break;
            };
            if rank < floor {
                break;
            }
            self.at += 1;
            let right = self.expression(rank + 1)?;
            let below = left.height.max(right.height);
            left = Tree::grow(
                Expr::Binary(
                    operator,
                    Box::new(left.expression),
                    Box::new(right.expression),
                ),
                below,
            )?;
        }
        self.depth -= 1;
        Ok(left)
    }

    fn operand(&mut self) -> Outcome<Tree> {
        if self.accept("-") {
            let value = self.expression(7)?;
            return Tree::grow(Expr::Negate(Box::new(value.expression)), value.height);
        }
        if self.accept("(") {
            let value = self.expression(0)?;
            self.expect(")")?;
            return Ok(value);
        }
        let slot = self.tokens.get_mut(self.at).ok_or(Unsupported)?;
        let token = std::mem::replace(slot, Token::Symbol(""));
        self.at += 1;
        match token {
            Token::Number(value) => Ok(Tree::leaf(Expr::Literal(value))),
            Token::Text(value) => Ok(Tree::leaf(Expr::Literal(Scalar::Text(value)))),
            Token::Column(name) => self.column(&name),
            Token::Table(table) => self.qualified(&table),
            Token::Name(name) if name.eq_ignore_ascii_case("NOT") => {
                let value = self.expression(3)?;
                Tree::grow(Expr::Not(Box::new(value.expression)), value.height)
            }
            Token::Name(name) => {
                if self.accept("(") {
                    self.call(&name.to_ascii_uppercase())
                } else {
                    self.qualified(&name)
                }
            }
            Token::Symbol(_) => Err(Unsupported),
        }
    }

    fn qualified(&mut self, table: &str) -> Outcome<Tree> {
        if table.to_lowercase() != self.catalog.table {
            return Err(Unsupported);
        }
        let Some(Token::Column(name)) = self.tokens.get(self.at) else {
            return Err(Unsupported);
        };
        let name = name.clone();
        self.at += 1;
        self.column(&name)
    }

    fn column(&mut self, name: &str) -> Outcome<Tree> {
        let index = *self
            .catalog
            .columns
            .get(&name.to_lowercase())
            .ok_or(Unsupported)?;
        if !self.references.contains(&index) {
            self.references.push(index);
        }
        Ok(Tree::leaf(Expr::Column(index)))
    }

    fn unit(&mut self) -> Outcome<Unit> {
        let Some(Token::Name(name)) = self.tokens.get(self.at) else {
            return Err(Unsupported);
        };
        let unit = match name.to_ascii_uppercase().as_str() {
            "SECOND" => Unit::Second,
            "MINUTE" => Unit::Minute,
            "HOUR" => Unit::Hour,
            "DAY" => Unit::Day,
            "WEEK" => Unit::Week,
            "MONTH" => Unit::Month,
            "QUARTER" => Unit::Quarter,
            "YEAR" => Unit::Year,
            _ => return Err(Unsupported),
        };
        self.at += 1;
        Ok(unit)
    }

    fn date_diff(&mut self) -> Outcome<Tree> {
        let start = self.expression(0)?;
        self.expect(",")?;
        let end = self.expression(0)?;
        self.expect(",")?;
        let unit = self.unit()?;
        self.expect(")")?;
        Tree::grow(
            Expr::DateDiff(unit, Box::new(start.expression), Box::new(end.expression)),
            start.height.max(end.height),
        )
    }

    fn format(&mut self) -> Outcome<Tree> {
        let value = self.expression(0)?;
        self.expect(",")?;
        let Some(Token::Text(pattern)) = self.tokens.get(self.at) else {
            return Err(Unsupported);
        };
        let pattern = Pattern::parse(pattern)?;
        self.at += 1;
        self.expect(")")?;
        Tree::grow(
            Expr::Format(Box::new(value.expression), pattern),
            value.height,
        )
    }

    fn arguments(&mut self) -> Outcome<(Vec<Expr>, usize)> {
        let mut arguments = Vec::new();
        let mut height = 0;
        if self.accept(")") {
            return Ok((arguments, height));
        }
        loop {
            let argument = self.expression(0)?;
            height = height.max(argument.height);
            arguments.push(argument.expression);
            if self.accept(")") {
                return Ok((arguments, height));
            }
            self.expect(",")?;
        }
    }

    fn call(&mut self, name: &str) -> Outcome<Tree> {
        match name {
            "DATEDIFF" => return self.date_diff(),
            "FORMAT" => return self.format(),
            _ => {}
        }
        let (mut arguments, height) = self.arguments()?;
        let function = match (name, arguments.len()) {
            ("BLANK", 0) => return Ok(Tree::leaf(Expr::Literal(Scalar::Blank))),
            ("TRUE", 0) => return Ok(Tree::leaf(Expr::Literal(Scalar::Boolean(true)))),
            ("FALSE", 0) => return Ok(Tree::leaf(Expr::Literal(Scalar::Boolean(false)))),
            ("TODAY", 0) => {
                let today = self.catalog.today.ok_or(Unsupported)?;
                return Ok(Tree::leaf(Expr::Literal(Scalar::Date(today))));
            }
            ("AND" | "OR" | "CONCATENATE", 2) => {
                let operator = match name {
                    "AND" => Operator::And,
                    "OR" => Operator::Or,
                    _ => Operator::Concatenate,
                };
                let right = arguments.pop().ok_or(Unsupported)?;
                let left = arguments.pop().ok_or(Unsupported)?;
                return Tree::grow(
                    Expr::Binary(operator, Box::new(left), Box::new(right)),
                    height,
                );
            }
            ("IF", 2 | 3) => Function::If,
            ("ISBLANK", 1) => Function::IsBlank,
            ("COALESCE", 2..) => Function::Coalesce,
            ("DIVIDE", 2 | 3) => Function::Divide,
            ("ABS", 1) => Function::Absolute,
            ("INT", 1) => Function::Floor,
            ("TRUNC", 1) => Function::Truncate,
            ("ROUND", 2) => Function::Round,
            ("TRIM", 1) => Function::Trim,
            ("LEFT", 1 | 2) => Function::Left,
            ("RIGHT", 1 | 2) => Function::Right,
            ("MID", 3) => Function::Middle,
            ("LEN", 1) => Function::Length,
            ("UPPER", 1) => Function::Upper,
            ("LOWER", 1) => Function::Lower,
            ("SUBSTITUTE", 3) => Function::Substitute,
            ("SWITCH", 3..) => Function::Switch,
            ("DATE", 3) => Function::Date,
            ("EOMONTH", 2) => Function::MonthEnd,
            ("EDATE", 2) => Function::MonthShift,
            ("YEAR", 1) => Function::Year,
            ("QUARTER", 1) => Function::Quarter,
            ("MONTH", 1) => Function::Month,
            ("DAY", 1) => Function::Day,
            _ => return Err(Unsupported),
        };
        Tree::grow(Expr::Call(function, arguments), height)
    }
}

fn evaluate(expression: &Expr, columns: &[Vec<Scalar>], row: usize) -> Outcome<Scalar> {
    let value = |expression: &Expr| evaluate(expression, columns, row);
    match expression {
        Expr::Literal(literal) => Ok(literal.clone()),
        Expr::Column(index) => columns
            .get(*index)
            .and_then(|column| column.get(row))
            .cloned()
            .ok_or(Unsupported),
        Expr::Negate(operand) => value(operand)?.negate(),
        Expr::Not(operand) => Ok(Scalar::Boolean(!value(operand)?.truth()?)),
        Expr::Binary(operator, left, right) => match operator {
            Operator::Or => Ok(Scalar::Boolean(
                value(left)?.truth()? || value(right)?.truth()?,
            )),
            Operator::And => Ok(Scalar::Boolean(
                value(left)?.truth()? && value(right)?.truth()?,
            )),
            Operator::Compare(comparison) => compare(*comparison, &value(left)?, &value(right)?),
            Operator::Concatenate => concatenate(&value(left)?, &value(right)?),
            Operator::Arithmetic(operation) => arithmetic(*operation, value(left)?, value(right)?),
        },
        Expr::DateDiff(unit, start, end) => {
            let start = period(*unit, value(start)?.date()?);
            let end = period(*unit, value(end)?.date()?);
            Ok(Scalar::Integer(end - start))
        }
        Expr::Format(operand, pattern) => pattern.render(&value(operand)?),
        Expr::Call(function, arguments) => call(*function, arguments, value),
    }
}

fn call(
    function: Function,
    arguments: &[Expr],
    value: impl Fn(&Expr) -> Outcome<Scalar>,
) -> Outcome<Scalar> {
    let argument = |index: usize| value(arguments.get(index).ok_or(Unsupported)?);
    let optional = |index: usize| arguments.get(index).map_or(Ok(Scalar::Blank), &value);
    let count = |index: usize| match arguments.get(index) {
        Some(count) => value(count)?.count(),
        None => Ok(1),
    };
    let first = argument(0)?;
    match function {
        Function::If => {
            if first.truth()? {
                argument(1)
            } else {
                optional(2)
            }
        }
        Function::IsBlank => Ok(Scalar::Boolean(first == Scalar::Blank)),
        Function::Coalesce => {
            let mut result = first;
            for alternative in &arguments[1..] {
                if result != Scalar::Blank {
                    break;
                }
                result = value(alternative)?;
            }
            Ok(result)
        }
        Function::Divide => match divide(first, argument(1)?)? {
            Some(quotient) => Ok(quotient),
            None => optional(2),
        },
        Function::Absolute => first.absolute(),
        Function::Floor => first.floor(),
        Function::Truncate => first.truncate(),
        Function::Round => first.round(argument(1)?.whole()?),
        Function::Trim => first.trim(),
        Function::Left => first.slice(|_| Some(0), count(1)?),
        Function::Right => {
            let count = count(1)?;
            first.slice(|length| Some(length.saturating_sub(count)), count)
        }
        Function::Middle => {
            let start = count(1)?;
            first.slice(|_| start.checked_sub(1), count(2)?)
        }
        Function::Length => {
            let length = first.characters()?.len();
            i64::try_from(length)
                .map(Scalar::Integer)
                .map_err(|_| Unsupported)
        }
        Function::Upper => first.cased(true),
        Function::Lower => first.cased(false),
        Function::Substitute => first.substitute(&argument(1)?, &argument(2)?),
        Function::Switch => {
            let (cases, rest) = arguments[1..].as_chunks::<2>();
            for [case, result] in cases {
                if compare(Comparison::Equal, &first, &value(case)?)?.truth()? {
                    return value(result);
                }
            }
            rest.first().map_or(Ok(Scalar::Blank), &value)
        }
        Function::Date => {
            let year = first.whole()?;
            let year = if (0..1900).contains(&year) {
                year + 1900
            } else {
                year
            };
            calendar_day(year, argument(1)?.whole()?, argument(2)?.whole()?)
                .map(|day| Scalar::Date(day.and_time(NaiveTime::MIN)))
                .ok_or(Unsupported)
        }
        Function::MonthEnd => {
            let start = first.date()?.date().with_day(1).ok_or(Unsupported)?;
            let months = argument(1)?.whole()?.checked_add(1).ok_or(Unsupported)?;
            moved(start, months, -1)
                .map(|day| Scalar::Date(day.and_time(NaiveTime::MIN)))
                .ok_or(Unsupported)
        }
        Function::MonthShift => {
            let start = first.date()?;
            if start.time() != NaiveTime::MIN {
                return Err(Unsupported);
            }
            moved(start.date(), argument(1)?.whole()?, 0)
                .map(|day| Scalar::Date(day.and_time(NaiveTime::MIN)))
                .ok_or(Unsupported)
        }
        Function::Year => Ok(Scalar::Integer(i64::from(first.date()?.year()))),
        Function::Quarter => Ok(Scalar::Integer(i64::from(first.date()?.month0() / 3) + 1)),
        Function::Month => Ok(Scalar::Integer(i64::from(first.date()?.month()))),
        Function::Day => Ok(Scalar::Integer(i64::from(first.date()?.day()))),
    }
}

impl Formula {
    pub fn parse(text: &str, catalog: &Catalog) -> Outcome<Self> {
        let tokens = tokenize(text)?;
        let cost = tokens.len();
        let mut parser = Parser {
            catalog,
            tokens,
            at: 0,
            depth: 0,
            references: Vec::new(),
        };
        let tree = parser.expression(0)?;
        if parser.at != parser.tokens.len() {
            return Err(Unsupported);
        }
        Ok(Self {
            expression: tree.expression,
            references: parser.references,
            cost,
        })
    }

    pub fn evaluate(&self, columns: &[Vec<Scalar>], row: usize) -> Outcome<Scalar> {
        evaluate(&self.expression, columns, row)
    }
}
