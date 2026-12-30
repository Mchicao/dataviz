use serde_json::{Value, json};
use std::time::{Duration, Instant};

mod along;
mod conditions;

pub const PROTOCOL: &str = "dataviz.tableau_formula.v1";
pub const MAX_INPUT_BYTES: u64 = 128 * 1024;
pub const OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const FORMULA_BYTES: usize = 64 * 1024;
const SCALAR_BYTES: usize = 16384;
const NODES: usize = 16_384;
const AST_DEPTH: usize = 512;
const NEST_DEPTH: usize = 200;
const WORK: usize = 100_000;
const DEADLINE: Duration = Duration::from_secs(4);
const NESTED_BRANCHES: usize = 24;

fn is_text(node: &Value) -> bool {
    let every = |from: usize| {
        node["children"].as_array().is_some_and(|children| {
            children.len() > from
                && children[from..].iter().any(is_text)
                && children[from..]
                    .iter()
                    .all(|child| is_text(child) || is_null(child))
        })
    };
    match node["kind"].as_str() {
        Some("literal") => node["value"].is_string() && node["data_type"] == "unknown",
        Some("func") => match node["name"].as_str() {
            Some("coalesce") => every(0),
            name => matches!(
                name,
                Some(
                    "to_string"
                        | "lower"
                        | "upper"
                        | "trim"
                        | "substring"
                        | "split"
                        | "regexp_replace"
                        | "regexp_extract"
                )
            ),
        },
        Some("binary") => node["op"] == "concat",
        Some("conditional") => every(1),
        _ => false,
    }
}

fn is_null(node: &Value) -> bool {
    node["kind"] == "literal" && node["value"].is_null()
}

const AGG_FUNCS: [&str; 7] = [
    "sum",
    "avg",
    "count",
    "count_distinct",
    "min",
    "max",
    "median",
];
const WINDOW_FUNCS: [&str; 5] = ["lookup", "min", "max", "sum", "size"];
const SCALAR_FUNCS: [&str; 30] = [
    "abs",
    "round",
    "floor",
    "ceil",
    "coalesce",
    "is_blank",
    "lower",
    "upper",
    "substring",
    "length",
    "trim",
    "year",
    "month",
    "day",
    "quarter",
    "hour",
    "minute",
    "second",
    "date_add",
    "date_diff",
    "date_trunc",
    "today",
    "now",
    "cast",
    "contains",
    "regexp_extract",
    "regexp_replace",
    "split",
    "to_string",
    "to_integer",
];

const RESERVED: [&str; 144] = [
    "abs",
    "acos",
    "and",
    "area",
    "asc",
    "ascii",
    "asin",
    "atan",
    "atan2",
    "attr",
    "avg",
    "buffer",
    "ceil",
    "ceiling",
    "char",
    "collect",
    "contains",
    "corr",
    "cos",
    "cot",
    "count",
    "countd",
    "covar",
    "covarp",
    "date",
    "dateadd",
    "datediff",
    "datename",
    "dateparse",
    "datepart",
    "datetime",
    "datetrunc",
    "day",
    "degrees",
    "desc",
    "difference",
    "distance",
    "div",
    "else",
    "elseif",
    "end",
    "endswith",
    "exclude",
    "exp",
    "find",
    "findnth",
    "first",
    "fixed",
    "float",
    "floor",
    "fullname",
    "hexbinx",
    "hexbiny",
    "hour",
    "ifnull",
    "iif",
    "in",
    "include",
    "index",
    "int",
    "intersection",
    "intersects",
    "iscurrentuser",
    "isdate",
    "ismemberof",
    "isnull",
    "isoquarter",
    "isoweek",
    "isoweekday",
    "isoyear",
    "isusername",
    "last",
    "left",
    "len",
    "length",
    "ln",
    "log",
    "lookup",
    "lower",
    "ltrim",
    "makedate",
    "makedatetime",
    "makeline",
    "makepoint",
    "maketime",
    "max",
    "median",
    "mid",
    "min",
    "minute",
    "month",
    "not",
    "now",
    "or",
    "outline",
    "percentile",
    "pi",
    "power",
    "previous_value",
    "proper",
    "quarter",
    "radians",
    "rank",
    "regexp_extract",
    "regexp_extract_nth",
    "regexp_match",
    "regexp_replace",
    "replace",
    "right",
    "round",
    "rtrim",
    "second",
    "shapetype",
    "sign",
    "sin",
    "size",
    "space",
    "split",
    "sqrt",
    "square",
    "startswith",
    "stdev",
    "stdevp",
    "str",
    "sum",
    "symdifference",
    "tan",
    "then",
    "to_integer",
    "today",
    "total",
    "trim",
    "upper",
    "userattribute",
    "userattributeincludes",
    "userdomain",
    "username",
    "validate",
    "var",
    "varp",
    "week",
    "when",
    "year",
    "zn",
];
const RESERVED_PREFIXES: [&str; 6] = [
    "model_", "rank_", "rawsql", "running_", "script_", "window_",
];

#[derive(Debug, PartialEq)]
enum Fail {
    DateFormat,
    Unsupported,
    Exhausted,
}

type Parsed<T> = Result<T, Fail>;

struct Node {
    value: Value,
    height: usize,
    size: usize,
    bytes: usize,
}

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    nest: usize,
    work: usize,
    started: Instant,
    output: usize,
    sources: Vec<&'a str>,
    locale: &'a str,
    along: bool,
}

impl Parser<'_> {
    fn spend(&mut self) -> Parsed<()> {
        self.work += 1;
        if self.work > WORK || self.started.elapsed() >= DEADLINE {
            return Err(Fail::Exhausted);
        }
        Ok(())
    }

    fn skip_ws(&mut self) {
        while let Some(byte) = self.bytes.get(self.pos) {
            if matches!(byte, b' ' | b'\t' | 0x0c | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn advance_char(&mut self) {
        self.pos += 1;
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|byte| byte & 0xc0 == 0x80)
        {
            self.pos += 1;
        }
    }

    fn ident_here(&mut self) -> Option<String> {
        let rest = &self.text[self.pos..];
        if !rest.starts_with(|first: char| first.is_alphabetic() || first == '_') {
            return None;
        }
        let end = rest
            .find(|next: char| !next.is_alphanumeric() && next != '_')
            .unwrap_or(rest.len());
        self.pos += end;
        Some(rest[..end].to_owned())
    }

    fn keyword_at(&mut self, keyword: &str) -> bool {
        self.skip_ws();
        let save = self.pos;
        match self.ident_here() {
            Some(ident) if ident.eq_ignore_ascii_case(keyword) => true,
            _ => {
                self.pos = save;
                false
            }
        }
    }

    fn expect_keyword(&mut self, keyword: &str) -> Parsed<()> {
        if self.keyword_at(keyword) {
            self.spend()
        } else {
            Err(Fail::Unsupported)
        }
    }

    fn scan_number(&mut self) -> String {
        let start = self.pos;
        if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|byte| byte.is_ascii_digit())
        {
            self.pos += 1;
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            while self
                .bytes
                .get(self.pos)
                .is_some_and(|byte| byte.is_ascii_digit())
            {
                self.pos += 1;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            let mut probe = self.pos + 1;
            if matches!(self.bytes.get(probe), Some(b'+' | b'-')) {
                probe += 1;
            }
            let digits = self.bytes[probe..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if digits > 0 {
                self.pos = probe + digits;
            }
        }
        self.text[start..self.pos].to_owned()
    }

    fn number_literal(&mut self) -> Parsed<Node> {
        let text = self.scan_number();
        self.spend()?;
        if text.contains(['.', 'e', 'E']) {
            let sign = if text.starts_with('-') { "-" } else { "" };
            let mut normalized = text.trim_start_matches(['+', '-']).to_owned();
            if normalized.starts_with('.') {
                normalized.insert(0, '0');
            }
            if normalized.contains(".e") {
                normalized = normalized.replace(".e", ".0e");
            }
            if normalized.contains(".E") {
                normalized = normalized.replace(".E", ".0E");
            }
            if normalized.ends_with('.') {
                normalized.push('0');
            }
            let number: f64 = format!("{sign}{normalized}")
                .parse()
                .map_err(|_| Fail::Unsupported)?;
            if !number.is_finite() {
                return Err(Fail::Exhausted);
            }
            return self.literal(json!(number));
        }
        let whole: i64 = text.parse().map_err(|_| Fail::Exhausted)?;
        self.literal(json!(whole))
    }

    fn scan_string(&mut self) -> Parsed<String> {
        let quote = self.bytes[self.pos];
        let start = self.pos;
        self.pos += 1;
        while let Some(byte) = self.bytes.get(self.pos) {
            if *byte == b'\\' {
                self.pos += 1;
                if self.pos >= self.bytes.len() {
                    return Err(Fail::Unsupported);
                }
                self.advance_char();
            } else if *byte == quote {
                self.pos += 1;
                let raw = &self.text[start..self.pos];
                if raw.len() > SCALAR_BYTES {
                    return Err(Fail::Exhausted);
                }
                return Ok(raw.to_owned());
            } else {
                self.pos += 1;
            }
        }
        Err(Fail::Unsupported)
    }

    fn unescape(raw: &str) -> String {
        let quote = raw.as_bytes()[0] as char;
        raw[1..raw.len() - 1]
            .replace(&format!("\\{quote}"), &quote.to_string())
            .replace("\\\\", "\\")
    }

    fn node(
        &mut self,
        kind: &str,
        value: Value,
        data_type: &str,
        name: &str,
        op: &str,
        children: Vec<Node>,
    ) -> Parsed<Node> {
        self.spend()?;
        let height = children.iter().map(|child| child.height).max().unwrap_or(0) + 1;
        if height > AST_DEPTH {
            return Err(Fail::Exhausted);
        }
        let size = 1 + children.iter().map(|child| child.size).sum::<usize>();
        if size > NODES {
            return Err(Fail::Exhausted);
        }
        let mut shell = json!({"kind":kind,"value":value,"data_type":data_type,"name":name,
                               "entity":"","op":op,"distinct":false,"children":[]});
        let bytes = serde_json::to_vec(&shell)
            .map_err(|_| Fail::Exhausted)?
            .len()
            + children.iter().map(|child| child.bytes).sum::<usize>()
            + children.len().saturating_sub(1);
        if self.output + bytes + 256 > OUTPUT_BYTES {
            return Err(Fail::Exhausted);
        }
        shell["children"] = Value::Array(children.into_iter().map(|child| child.value).collect());
        Ok(Node {
            value: shell,
            height,
            size,
            bytes,
        })
    }

    fn literal(&mut self, value: Value) -> Parsed<Node> {
        self.node("literal", value, "unknown", "", "", Vec::new())
    }

    fn boolean(&mut self, value: bool) -> Parsed<Node> {
        self.node("literal", json!(value), "boolean", "", "", Vec::new())
    }

    fn binary(&mut self, op: &str, left: Node, right: Node) -> Parsed<Node> {
        self.node("binary", Value::Null, "unknown", "", op, vec![left, right])
    }

    fn field(&mut self, kind: &str, name: &str) -> Parsed<Node> {
        self.node(kind, Value::Null, "unknown", name, "", Vec::new())
    }

    fn scan_to_rsb(&mut self) -> Parsed<String> {
        self.skip_ws();
        let start = self.pos;
        self.pos = name_end(self.bytes, start).ok_or(Fail::Unsupported)?;
        let name = self.text[start..self.pos].trim_matches(['[', ']']);
        if name.is_empty() {
            return Err(Fail::Unsupported);
        }
        if name.len() > SCALAR_BYTES {
            return Err(Fail::Exhausted);
        }
        self.pos += 1;
        Ok(name.to_owned())
    }

    fn bracket_name(&mut self) -> Parsed<String> {
        if self.bytes.get(self.pos) != Some(&b'[') {
            return Err(Fail::Unsupported);
        }
        self.pos += 1;
        self.scan_to_rsb()
    }

    fn expression(&mut self) -> Parsed<Node> {
        if self.keyword_at("IF") {
            return self.if_expr();
        }
        if self.keyword_at("CASE") {
            return self.case_expr();
        }
        self.or_expr()
    }

    fn if_expr(&mut self) -> Parsed<Node> {
        let mut branches = vec![(self.expression()?, {
            self.expect_keyword("THEN")?;
            self.expression()?
        })];
        loop {
            if !self.keyword_at("ELSEIF") {
                break;
            }
            self.spend()?;
            let condition = self.expression()?;
            self.expect_keyword("THEN")?;
            branches.push((condition, self.expression()?));
        }
        let fallback = if self.keyword_at("ELSE") {
            self.expression()?
        } else {
            self.literal(Value::Null)?
        };
        self.expect_keyword("END")?;
        self.choices(branches, fallback)
    }

    fn choices(&mut self, branches: Vec<(Node, Node)>, fallback: Node) -> Parsed<Node> {
        let mut fallback = self.value(fallback)?;
        let branches = branches
            .into_iter()
            .map(|(condition, value)| {
                Ok((self.decided(&condition.value, true)?, self.value(value)?))
            })
            .collect::<Parsed<Vec<_>>>()?;
        let flat = branches.len() > NESTED_BRANCHES
            && branches
                .iter()
                .all(|(_, value)| value.value["kind"] == "literal" && !is_null(&value.value));
        if flat {
            let mut options = Vec::with_capacity(branches.len() + 1);
            for (condition, value) in branches {
                let otherwise = self.literal(Value::Null)?;
                options.push(self.conditional(condition, value, otherwise)?);
            }
            options.push(fallback);
            return self.func("coalesce", options);
        }
        for (condition, value) in branches.into_iter().rev() {
            fallback = self.conditional(condition, value, fallback)?;
        }
        Ok(fallback)
    }

    fn func(&mut self, name: &str, args: Vec<Node>) -> Parsed<Node> {
        self.node("func", Value::Null, "unknown", name, "", args)
    }

    fn conditional(&mut self, condition: Node, yes: Node, no: Node) -> Parsed<Node> {
        self.node(
            "conditional",
            Value::Null,
            "unknown",
            "",
            "",
            vec![condition, yes, no],
        )
    }

    fn whole(&mut self, value: i64) -> Parsed<Node> {
        self.literal(json!(value))
    }

    fn truncated(&mut self, date: Node, unit: &str) -> Parsed<Node> {
        let unit = self.literal(json!(unit))?;
        self.func("date_trunc", vec![date, unit])
    }

    fn moment(&mut self) -> Parsed<Node> {
        self.pos += 1;
        let rest = &self.text[self.pos..];
        let end = rest.find('#').ok_or(Fail::Unsupported)?;
        let text = rest[..end].trim();
        self.pos += end + 1;
        self.spend()?;
        let digits = |pattern: &str| {
            text.len() == pattern.len()
                && text.bytes().zip(pattern.bytes()).all(|(byte, expected)| {
                    if expected == b'0' {
                        byte.is_ascii_digit()
                    } else {
                        byte == expected
                    }
                })
        };
        let data_type = if digits("0000-00-00") {
            "date"
        } else if digits("0000-00-00 00:00:00") {
            "timestamp"
        } else {
            return Err(Fail::Unsupported);
        };
        self.node("literal", json!(text), data_type, "", "", Vec::new())
    }

    fn date_function(&mut self, function: &str, args: Vec<Node>) -> Parsed<Node> {
        let mut args = args.into_iter();
        let unit = args
            .next()
            .filter(|unit| unit.value["kind"] == "literal")
            .and_then(|unit| unit.value["value"].as_str().map(str::to_ascii_lowercase))
            .ok_or(Fail::Unsupported)?;
        let unit = unit.as_str();
        let mut next = || args.next().ok_or(Fail::Unsupported);
        let result = match function {
            "datepart" => {
                let date = next()?;
                match unit {
                    "year" | "quarter" | "month" | "day" | "hour" | "minute" | "second" => {
                        self.func(unit, vec![date])?
                    }
                    "weekday" => {
                        let start = self.truncated(date.clone_value(), "week_sunday")?;
                        let day = self.truncated(date, "day")?;
                        let days = self.func("date_diff", vec![start, day])?;
                        let one = self.whole(1)?;
                        self.binary("add", days, one)?
                    }
                    _ => return Err(Fail::Unsupported),
                }
            }
            "dateadd" => {
                let (count, date) = (next()?, next()?);
                let (unit, times) = match unit {
                    "day" => ("days", 1),
                    "week" => ("weeks", 1),
                    "month" => ("months", 1),
                    "quarter" => ("months", 3),
                    "year" => ("months", 12),
                    "hour" => ("hours", 1),
                    "minute" => ("minutes", 1),
                    "second" => ("seconds", 1),
                    _ => return Err(Fail::Unsupported),
                };
                let count = if times == 1 {
                    count
                } else {
                    let times = self.whole(times)?;
                    self.binary("mul", count, times)?
                };
                let unit = self.literal(json!(unit))?;
                self.func("date_add", vec![date, unit, count])?
            }
            _ => {
                let (start, end) = (next()?, next()?);
                match unit {
                    "day" => {
                        let start = self.truncated(start, "day")?;
                        let end = self.truncated(end, "day")?;
                        self.func("date_diff", vec![start, end])?
                    }
                    "week" => {
                        let start = self.truncated(start, "week_sunday")?;
                        let end = self.truncated(end, "week_sunday")?;
                        let days = self.func("date_diff", vec![start, end])?;
                        let week = self.whole(7)?;
                        let weeks = self.binary("div", days, week)?;
                        self.func("to_integer", vec![weeks])?
                    }
                    "year" | "quarter" | "month" => {
                        let earlier = self.func("year", vec![start.clone_value()])?;
                        let later = self.func("year", vec![end.clone_value()])?;
                        let years = self.binary("sub", later, earlier)?;
                        if unit == "year" {
                            years
                        } else {
                            let count = self.whole(if unit == "month" { 12 } else { 4 })?;
                            let whole = self.binary("mul", years, count)?;
                            let earlier = self.func(unit, vec![start])?;
                            let later = self.func(unit, vec![end])?;
                            let rest = self.binary("sub", later, earlier)?;
                            self.binary("add", whole, rest)?
                        }
                    }
                    _ => return Err(Fail::Unsupported),
                }
            }
        };
        if args.next().is_some() {
            return Err(Fail::Unsupported);
        }
        Ok(result)
    }

    fn text_function(&mut self, function: &str, args: Vec<Node>) -> Parsed<Node> {
        const REST: i64 = 1 << 30;
        let count = args.len();
        let mut args = args.into_iter();
        let text = args.next().ok_or(Fail::Unsupported)?;
        let second = args.next().ok_or(Fail::Unsupported)?;
        if function == "mid" {
            if count > 3 {
                return Err(Fail::Unsupported);
            }
            let start = second.value["value"]
                .as_i64()
                .filter(|start| second.value["kind"] == "literal" && *start >= 1)
                .ok_or(Fail::Unsupported)?;
            let start = self.whole(start - 1)?;
            let length = match args.next() {
                Some(length) if length.value["value"].is_u64() => length,
                Some(_) => return Err(Fail::Unsupported),
                None => self.whole(REST)?,
            };
            return self.func("substring", vec![text, start, length]);
        }
        if count != 2 || second.value["kind"] != "literal" {
            return Err(Fail::Unsupported);
        }
        let length = match function {
            "right" => second.value["value"]
                .as_i64()
                .filter(|length| *length >= 0)
                .ok_or(Fail::Unsupported)?,
            _ => second.value["value"]
                .as_str()
                .filter(|pattern| !pattern.is_empty())
                .ok_or(Fail::Unsupported)?
                .chars()
                .count() as i64,
        };
        let size = self.whole(length)?;
        let start = if function == "startswith" {
            self.whole(0)?
        } else {
            let total = self.func("length", vec![text.clone_value()])?;
            let size = self.whole(length)?;
            self.binary("sub", total, size)?
        };
        let part = self.func("substring", vec![text, start, size])?;
        if function == "right" {
            Ok(part)
        } else {
            self.binary("eq", part, second)
        }
    }

    fn case_expr(&mut self) -> Parsed<Node> {
        let selector = self.operand()?;
        let mut branches = Vec::new();
        loop {
            if branches.is_empty() {
                self.expect_keyword("WHEN")?;
            } else if !self.keyword_at("WHEN") {
                break;
            }
            self.spend()?;
            let key = self.operand()?;
            self.expect_keyword("THEN")?;
            branches.push((key, self.expression()?));
        }
        let fallback = if self.keyword_at("ELSE") {
            self.expression()?
        } else {
            self.literal(Value::Null)?
        };
        self.expect_keyword("END")?;
        let mut tests = Vec::with_capacity(branches.len());
        for (key, value) in branches {
            tests.push((self.compared("eq", selector.clone_value(), key)?, value));
        }
        self.choices(tests, fallback)
    }

    fn or_expr(&mut self) -> Parsed<Node> {
        let mut left = self.and_expr()?;
        loop {
            if !self.keyword_at("OR") {
                break;
            }
            self.spend()?;
            let right = self.and_expr()?;
            left = self.binary("or", left, right)?;
        }
        Ok(left)
    }

    fn and_expr(&mut self) -> Parsed<Node> {
        let mut left = self.negation()?;
        loop {
            if !self.keyword_at("AND") {
                break;
            }
            self.spend()?;
            let right = self.negation()?;
            left = self.binary("and", left, right)?;
        }
        Ok(left)
    }

    fn negation(&mut self) -> Parsed<Node> {
        if !self.keyword_at("NOT") {
            return self.comparison();
        }
        self.enter()?;
        self.spend()?;
        let inner = self.negation()?;
        self.nest -= 1;
        self.node("unary", Value::Null, "unknown", "", "not", vec![inner])
    }

    fn listed(&mut self, tested: Node) -> Parsed<Node> {
        if !self.eat(b'(') {
            return Err(Fail::Unsupported);
        }
        let mut tests = Vec::new();
        loop {
            let option = self.operand()?;
            if is_null(&option.value) {
                return Err(Fail::Unsupported);
            }
            tests.push(self.compared("eq", tested.clone_value(), option)?);
            if !self.eat(b',') {
                break;
            }
        }
        if !self.eat(b')') {
            return Err(Fail::Unsupported);
        }
        while tests.len() > 1 {
            let mut pairs = Vec::with_capacity(tests.len().div_ceil(2));
            let mut items = tests.into_iter();
            while let Some(left) = items.next() {
                pairs.push(match items.next() {
                    Some(right) => self.binary("or", left, right)?,
                    None => left,
                });
            }
            tests = pairs;
        }
        tests.pop().ok_or(Fail::Unsupported)
    }

    fn comparison(&mut self) -> Parsed<Node> {
        let left = self.sum_expr()?;
        if self.keyword_at("IN") {
            self.spend()?;
            let tested = self.value(left)?;
            return self.listed(tested);
        }
        let op = match self.peek() {
            Some(b'<') if self.bytes.get(self.pos + 1) == Some(&b'>') => {
                self.pos += 2;
                "ne"
            }
            Some(b'!') if self.bytes.get(self.pos + 1) == Some(&b'=') => {
                self.pos += 2;
                "ne"
            }
            Some(b'<') if self.bytes.get(self.pos + 1) == Some(&b'=') => {
                self.pos += 2;
                "le"
            }
            Some(b'>') if self.bytes.get(self.pos + 1) == Some(&b'=') => {
                self.pos += 2;
                "ge"
            }
            Some(b'=') => {
                self.pos += 1 + usize::from(self.bytes.get(self.pos + 1) == Some(&b'='));
                "eq"
            }
            Some(b'<') => {
                self.pos += 1;
                "lt"
            }
            Some(b'>') => {
                self.pos += 1;
                "gt"
            }
            _ => return Ok(left),
        };
        self.spend()?;
        let right = self.sum_expr()?;
        let (left, right) = (self.value(left)?, self.value(right)?);
        self.compared(op, left, right)
    }

    fn sum_expr(&mut self) -> Parsed<Node> {
        let mut left = self.product()?;
        while let Some(byte) = self.peek() {
            if byte != b'+' && byte != b'-' {
                break;
            }
            self.pos += 1;
            self.spend()?;
            let right = self.product()?;
            let (before, right) = (self.value(left)?, self.value(right)?);
            let op = match byte {
                b'+' if is_text(&before.value) || is_text(&right.value) => "concat",
                b'+' => "add",
                _ => "sub",
            };
            left = self.binary(op, before, right)?;
        }
        Ok(left)
    }

    fn product(&mut self) -> Parsed<Node> {
        let mut left = self.unary()?;
        while let Some(byte) = self.peek() {
            let op = match byte {
                b'*' => "mul",
                b'/' => "div",
                b'%' => "mod",
                _ => break,
            };
            self.pos += 1;
            self.spend()?;
            let right = self.unary()?;
            let (before, right) = (self.value(left)?, self.value(right)?);
            left = self.binary(op, before, right)?;
        }
        Ok(left)
    }

    fn unary(&mut self) -> Parsed<Node> {
        self.enter()?;
        let result = self.unary_inner();
        self.nest -= 1;
        result
    }

    fn unary_inner(&mut self) -> Parsed<Node> {
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'-') && !self.signed_number_next() {
            self.pos += 1;
            self.spend()?;
            let inner = self.unary()?;
            let inner = self.value(inner)?;
            return self.node("unary", Value::Null, "unknown", "", "neg", vec![inner]);
        }
        if self.keyword_at("NOT") {
            self.spend()?;
            let inner = self.unary()?;
            return self.node("unary", Value::Null, "unknown", "", "not", vec![inner]);
        }
        self.atom()
    }

    fn signed_number_next(&self) -> bool {
        match self.bytes.get(self.pos + 1) {
            Some(byte) if byte.is_ascii_digit() => true,
            Some(b'.') => self
                .bytes
                .get(self.pos + 2)
                .is_some_and(|byte| byte.is_ascii_digit()),
            _ => false,
        }
    }

    fn atom(&mut self) -> Parsed<Node> {
        self.spend()?;
        match self.peek() {
            Some(b'(') => {
                self.enter()?;
                self.pos += 1;
                let inner = self.expression()?;
                if !self.eat(b')') {
                    return Err(Fail::Unsupported);
                }
                self.nest -= 1;
                Ok(inner)
            }
            Some(b'[') => self.reference(),
            Some(b'{') => self.lod_expr(),
            Some(b'#') => self.moment(),
            Some(b'\'') | Some(b'"') => {
                let raw = self.scan_string()?;
                let value = Self::unescape(&raw);
                if value.len() > SCALAR_BYTES {
                    return Err(Fail::Exhausted);
                }
                self.literal(json!(value))
            }
            Some(byte) if byte.is_ascii_digit() => self.number_literal(),
            Some(b'-') | Some(b'+') if self.signed_number_next() => self.number_literal(),
            Some(b'.')
                if self
                    .bytes
                    .get(self.pos + 1)
                    .is_some_and(|b| b.is_ascii_digit()) =>
            {
                self.number_literal()
            }
            Some(byte) if byte.is_ascii_alphabetic() || byte == b'_' || !byte.is_ascii() => {
                self.name_atom()
            }
            _ => Err(Fail::Unsupported),
        }
    }

    fn enter(&mut self) -> Parsed<()> {
        self.nest += 1;
        if self.nest > NEST_DEPTH {
            return Err(Fail::Exhausted);
        }
        Ok(())
    }

    fn name_atom(&mut self) -> Parsed<Node> {
        let ident = self.ident_here().ok_or(Fail::Unsupported)?;
        match ident.to_ascii_uppercase().as_str() {
            "IF" => return self.if_expr(),
            "CASE" => return self.case_expr(),
            "TRUE" => return self.boolean(true),
            "FALSE" => return self.boolean(false),
            "NULL" => return self.literal(Value::Null),
            _ => {}
        }
        if !self.eat(b'(') {
            return self.bare_field(&ident);
        }
        self.enter()?;
        let function = ident.to_ascii_lowercase();
        let mut args = Vec::new();
        if !self.eat(b')') {
            args.push(if function == "iif" {
                self.expression()?
            } else {
                self.operand()?
            });
            while self.eat(b',') {
                args.push(self.operand()?);
            }
            if !self.eat(b')') {
                return Err(Fail::Unsupported);
            }
        }
        self.nest -= 1;
        self.function_call(&function, args)
    }

    fn bare_field(&mut self, name: &str) -> Parsed<Node> {
        let word = name.to_ascii_lowercase();
        if RESERVED.contains(&word.as_str())
            || RESERVED_PREFIXES
                .iter()
                .any(|prefix| word.starts_with(prefix))
        {
            return Err(Fail::Unsupported);
        }
        if name.len() > SCALAR_BYTES {
            return Err(Fail::Exhausted);
        }
        self.field("field_ref", name)
    }

    fn window(&mut self, name: &str, op: &str, args: Vec<Node>) -> Parsed<Node> {
        self.node("window", Value::Null, "unknown", name, op, args)
    }

    fn function_call(&mut self, function: &str, mut args: Vec<Node>) -> Parsed<Node> {
        if self.along
            && let Some((operation, count)) = along::operation(function, &args)
        {
            args.truncate(count);
            return self.window("lookup", &operation, args);
        }
        if self.along && (matches!(function, "size" | "lookup") || function.starts_with("window_"))
        {
            return Err(Fail::Unsupported);
        }
        if function == "replace" {
            let [text, pattern, replacement]: [Node; 3] =
                args.try_into().map_err(|_| Fail::Unsupported)?;
            let search = pattern.value["value"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(Fail::Unsupported)?;
            let replace = replacement.value["value"]
                .as_str()
                .ok_or(Fail::Unsupported)?;
            let mut escaped = String::new();
            for c in search.chars() {
                if r"\.^$*+?{}[]()|".contains(c) {
                    escaped.push('\\');
                }
                escaped.push(c);
            }
            let pattern = self.literal(json!(escaped))?;
            let replacement = self.literal(json!(replace.replace('\\', "\\\\")))?;
            return self.node(
                "func",
                Value::Null,
                "unknown",
                "regexp_replace",
                "",
                vec![text, pattern, replacement],
            );
        }
        if function == "iif" {
            return self.iif(args);
        }
        if function == "left" {
            let [text, length]: [Node; 2] = args.try_into().map_err(|_| Fail::Unsupported)?;
            if length.value["kind"] != "literal" || !length.value["value"].is_u64() {
                return Err(Fail::Unsupported);
            }
            let start = self.literal(json!(0))?;
            return self.node(
                "func",
                Value::Null,
                "unknown",
                "substring",
                "",
                vec![text, start, length],
            );
        }
        if function == "datetrunc" {
            if !(2..=3).contains(&args.len()) {
                return Err(Fail::Unsupported);
            }
            let text = |node: &Node| {
                node.value["value"]
                    .as_str()
                    .filter(|_| node.value["kind"] == "literal")
                    .map(str::to_ascii_lowercase)
            };
            let unit = match (
                text(&args[0]).as_deref(),
                args.get(2).map(text).as_ref().map(Option::as_deref),
            ) {
                (Some(unit @ ("year" | "quarter" | "month" | "day")), None) => unit.to_owned(),
                (Some("week"), None | Some(Some("sunday"))) => "week_sunday".to_owned(),
                (Some("week"), Some(Some("monday"))) | (Some("iso-week"), None) => {
                    "week_monday".to_owned()
                }
                _ => return Err(Fail::Unsupported),
            };
            let unit = self.literal(json!(unit))?;
            let date = args.swap_remove(1);
            return self.node(
                "func",
                Value::Null,
                "unknown",
                "date_trunc",
                "",
                vec![date, unit],
            );
        }
        if function == "zn" {
            let [value]: [Node; 1] = args.try_into().map_err(|_| Fail::Unsupported)?;
            let zero = self.literal(json!(0))?;
            return self.node(
                "func",
                Value::Null,
                "unknown",
                "coalesce",
                "",
                vec![value, zero],
            );
        }
        if function == "isnull" {
            let [argument]: [Node; 1] = args.try_into().map_err(|_| Fail::Unsupported)?;
            let null = self.literal(Value::Null)?;
            return self.binary("eq", argument, null);
        }
        if function == "size" {
            return self.window("size", "", Vec::new());
        }
        match (function, args.len()) {
            ("today" | "now", 0) => return self.func(function, args),
            ("datediff" | "dateadd" | "datepart", 2..) => {
                return self.date_function(function, args);
            }
            ("date" | "datetime", 1) | ("dateparse", 2) => {
                let value = args.pop().ok_or(Fail::Unsupported)?;
                let mode = if let Some(format) = args.first() {
                    let mode = format.value["value"].as_str().ok_or(Fail::DateFormat)?;
                    if format.value["kind"] != "literal"
                        || mode.starts_with("auto")
                        || (mode.contains("MMM")
                            && !self.locale.is_empty()
                            && !self
                                .locale
                                .split(['-', '_'])
                                .next()
                                .is_some_and(|lang| lang.eq_ignore_ascii_case("en")))
                        || dataviz_relative_date::written::patterns(mode).is_empty()
                    {
                        return Err(Fail::DateFormat);
                    }
                    mode
                } else {
                    dataviz_relative_date::written::automatic(self.locale)
                };
                let mode = self.literal(json!(mode))?;
                return self.func(
                    if function == "date" {
                        "parse_date"
                    } else {
                        "parse_datetime"
                    },
                    vec![value, mode],
                );
            }
            ("startswith" | "endswith" | "right" | "mid", _) => {
                return self.text_function(function, args);
            }
            ("min" | "max", 2) => {
                let right = args.pop().ok_or(Fail::Unsupported)?;
                let left = args.pop().ok_or(Fail::Unsupported)?;
                let (first, second) = if function == "min" {
                    ("le", "gt")
                } else {
                    ("ge", "lt")
                };
                let keeps = self.binary(first, left.clone_value(), right.clone_value())?;
                let changes = self.binary(second, left.clone_value(), right.clone_value())?;
                let null = self.literal(Value::Null)?;
                let otherwise = self.conditional(changes, right, null)?;
                return self.conditional(keeps, left, otherwise);
            }
            (_, 0) => return Err(Fail::Unsupported),
            _ => {}
        }
        let aggregate = match function {
            "countd" => "count_distinct",
            other => other,
        };
        if AGG_FUNCS.contains(&aggregate) {
            if args.len() > 1 {
                return Err(Fail::Unsupported);
            }
            return self.node("agg", Value::Null, "unknown", aggregate, "", args);
        }
        if let Some(window) = function.strip_prefix("window_") {
            if !WINDOW_FUNCS.contains(&window) {
                return Err(Fail::Unsupported);
            }
            return self.window(window, "", args);
        }
        if function == "lookup" {
            return self.window("lookup", "", args);
        }
        let mapped = match function {
            "int" | "to_integer" if args.len() != 1 => return Err(Fail::Unsupported),
            "int" => "to_integer",
            "ifnull" => "coalesce",
            "len" => "length",
            "regexp_extract_nth" => "regexp_extract",
            "str" => "to_string",
            other => other,
        };
        if !SCALAR_FUNCS.contains(&mapped) {
            return Err(Fail::Unsupported);
        }
        self.node("func", Value::Null, "unknown", mapped, "", args)
    }

    fn reference(&mut self) -> Parsed<Node> {
        self.pos += 1;
        self.skip_ws();
        let save = self.pos;
        let keyword = self
            .bytes
            .get(save..save + 10)
            .is_some_and(|slice| slice.eq_ignore_ascii_case(b"parameters"));
        if keyword && self.bytes.get(save + 10) == Some(&b']') {
            self.pos = save + 11;
            if !self.eat(b'.') {
                return Err(Fail::Unsupported);
            }
            self.skip_ws();
            let name = self.bracket_name()?;
            return self.field("parameter_ref", &name);
        }
        self.pos = save;
        let name = self.scan_to_rsb()?;
        if self.bytes[self.pos..].starts_with(b".[") && self.sources.contains(&name.as_str()) {
            self.pos += 1;
            let field = self.bracket_name()?;
            let mut node = self.field("field_ref", &field)?;
            node.bytes += name.len() * 6;
            node.value["entity"] = json!(name);
            return Ok(node);
        }
        self.field("field_ref", &name)
    }

    fn lod_expr(&mut self) -> Parsed<Node> {
        self.enter()?;
        self.pos += 1;
        self.skip_ws();
        self.spend()?;
        let start = self.pos;
        let kind = self
            .ident_here()
            .map(|kind| kind.to_ascii_lowercase())
            .filter(|kind| matches!(kind.as_str(), "fixed" | "include" | "exclude" | "along"));
        let Some(kind) = kind else {
            self.pos = start;
            let body = self.operand()?;
            if !self.eat(b'}') {
                return Err(Fail::Unsupported);
            }
            self.nest -= 1;
            return self.node("lod", Value::Null, "unknown", "fixed", "", vec![body]);
        };
        let mut fields = Vec::new();
        if self.peek() != Some(b':') {
            fields.push(self.operand()?);
            while self.eat(b',') {
                fields.push(self.operand()?);
            }
        }
        let is_along = kind == "along";
        let addressed = fields.len();
        if is_along && self.keyword_at("EVERY") {
            fields.push(self.operand()?);
            while self.eat(b',') {
                fields.push(self.operand()?);
            }
        }
        if !self.eat(b':') || (is_along && (self.along || addressed == 0)) {
            return Err(Fail::Unsupported);
        }
        self.along |= is_along;
        let body = self.operand()?;
        if !self.eat(b'}') {
            return Err(Fail::Unsupported);
        }
        self.nest -= 1;
        let mut children = vec![body];
        children.extend(fields);
        if is_along {
            self.along = false;
            return self.window("lookup", &format!("along:{addressed}"), children);
        }
        self.node("lod", Value::Null, "unknown", &kind, "", children)
    }
}

impl Node {
    fn subtree(value: &Value) -> Parsed<Node> {
        let mut pending = vec![(value, 1)];
        let mut height = 0;
        let mut size = 0;
        while let Some((item, depth)) = pending.pop() {
            size += 1;
            height = height.max(depth);
            for child in item["children"].as_array().ok_or(Fail::Unsupported)? {
                pending.push((child, depth + 1));
            }
        }
        Ok(Node {
            value: value.clone(),
            height,
            size,
            bytes: serde_json::to_vec(value)
                .map_err(|_| Fail::Exhausted)?
                .len(),
        })
    }

    fn clone_value(&self) -> Node {
        Node {
            value: self.value.clone(),
            height: self.height,
            size: self.size,
            bytes: self.bytes,
        }
    }
}

fn name_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    while index < bytes.len() {
        if bytes[index] != b']' {
            index += 1;
        } else if bytes.get(index + 1) == Some(&b']') {
            index += 2;
        } else {
            return Some(index);
        }
    }
    None
}

fn text_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start + 1;
    while index < bytes.len() && bytes[index] != bytes[start] {
        index += 1 + usize::from(bytes[index] == b'\\');
    }
    index + 1
}

fn strip_comments(formula: &str) -> String {
    let bytes = formula.as_bytes();
    let mut output = String::with_capacity(formula.len());
    let mut kept = 0;
    let mut index = 0;
    while index < bytes.len() {
        let rest = &bytes[index..];
        let end = match rest {
            [b'/', b'/', ..] => rest
                .iter()
                .position(|byte| matches!(byte, b'\r' | b'\n'))
                .map_or(bytes.len(), |length| index + length),
            [b'/', b'*', ..] => match rest[2..].windows(2).position(|pair| pair == b"*/") {
                Some(length) => index + length + 4,
                None => break,
            },
            [b'\'' | b'"', ..] => {
                index = text_end(bytes, index);
                continue;
            }
            [b'[', ..] => {
                index = name_end(bytes, index + 1).unwrap_or(bytes.len()) + 1;
                continue;
            }
            _ => {
                index += 1;
                continue;
            }
        };
        output.push_str(&formula[kept..index]);
        output.push(' ');
        index = end;
        kept = end;
    }
    output.push_str(&formula[kept..]);
    output
}

fn parse_formula(formula: &str, sources: Vec<&str>, locale: &str) -> Parsed<Value> {
    let mut parser = Parser {
        text: formula,
        bytes: formula.as_bytes(),
        pos: 0,
        nest: 0,
        work: 0,
        started: Instant::now(),
        output: 128,
        sources,
        locale,
        along: false,
    };
    let result = parser.operand()?;
    parser.skip_ws();
    if parser.pos != formula.len() {
        return Err(Fail::Unsupported);
    }
    Ok(result.value)
}

fn error(code: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"protocol":PROTOCOL,"status":"error","code":code}))
        .unwrap_or_default()
}

pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    let request: Value = match serde_json::from_slice(input) {
        Ok(request) => request,
        Err(_) => return error("invalid"),
    };
    let run = || -> Result<Value, Fail> {
        let object = request.as_object().ok_or(Fail::Unsupported)?;
        let sources = match object.get("sources") {
            None => Vec::new(),
            Some(names) => names
                .as_array()
                .and_then(|names| names.iter().map(Value::as_str).collect())
                .ok_or(Fail::Unsupported)?,
        };
        let locale = match object.get("locale") {
            Some(v) => v.as_str().ok_or(Fail::Unsupported)?,
            None => "",
        };
        let expected = 2
            + usize::from(object.contains_key("sources"))
            + usize::from(object.contains_key("locale"));
        if object.len() != expected || request["protocol"] != PROTOCOL {
            return Err(Fail::Unsupported);
        }
        let formula = request["formula"].as_str().ok_or(Fail::Unsupported)?;
        if formula.len() > FORMULA_BYTES {
            return Err(Fail::Exhausted);
        }
        let cleaned = strip_comments(formula);
        let cleaned = cleaned.trim();
        if cleaned.is_empty() {
            return Err(Fail::Unsupported);
        }
        parse_formula(cleaned, sources, locale)
    };
    let response = match run() {
        Ok(expression) => json!({"protocol":PROTOCOL,"status":"ok","expression":expression}),
        Err(Fail::DateFormat) => return error("unsupported_date_format"),
        Err(Fail::Unsupported) => {
            json!({"protocol":PROTOCOL,"status":"error","code":"unsupported"})
        }
        Err(Fail::Exhausted) => json!({"protocol":PROTOCOL,"status":"error","code":"exhausted"}),
    };
    let encoded = serde_json::to_vec(&response).unwrap_or_default();
    if encoded.len() > OUTPUT_BYTES {
        return error("exhausted");
    }
    encoded
}
