use regex::Regex;
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

const PROTOCOL: &str = "dataviz.dax_lowering.v2";
const INPUT_BYTES: u64 = 4 * 1024 * 1024;
const OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const EXPRESSIONS: usize = 8192;
const REFERENCES: usize = 8192;
const FORMULA_BYTES: usize = 16384;
const SCALAR_BYTES: usize = 4096;
const TOKENS: usize = 2048;
const PARSE_DEPTH: usize = 32;
const TREE_DEPTH: usize = 64;
const VISITS: usize = 8192;
const MODEL_VISITS: usize = 65536;
const REQUEST_WORK: usize = 1 << 20;
const DEADLINE: Duration = Duration::from_secs(4);
const WHOLE_MIN: i128 = -(1_i128 << 63) + 1;
const WHOLE_MAX: i128 = (1_i128 << 63) - 2;
const EXACT_DOUBLE_INTEGER: i128 = 1_i128 << 53;

#[derive(Debug, PartialEq)]
enum Fail {
    Unsupported,
    Exhausted,
}

type Lowered<T> = Result<T, Fail>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Class {
    Const,
    Dense,
    Nullable,
    Reference,
    Blank,
    Other,
}

#[derive(Clone, Copy, PartialEq)]
enum ColumnType {
    NumericOrDate,
    Text,
    Boolean,
    Unknown,
}

#[derive(Clone)]
struct Node {
    value: Value,
    height: usize,
    size: usize,
    bytes: usize,
    class: Class,
    column_type: ColumnType,
}

fn encoded_len(value: &Value) -> Lowered<usize> {
    serde_json::to_vec(value)
        .map(|encoded| encoded.len())
        .map_err(|_| Fail::Exhausted)
}

fn class_of(kind: &str, value: &Value, name: &str, op: &str, children: &[Node]) -> Class {
    let classes: Vec<Class> = children.iter().map(|child| child.class).collect();
    let within = |allowed: &[Class]| classes.iter().all(|class| allowed.contains(class));
    match kind {
        "literal" if value.is_null() => Class::Blank,
        "literal" if value.is_number() => Class::Const,
        "measure_ref" => Class::Reference,
        "agg" if matches!(name, "sum" | "avg") && children.len() == 1 => {
            if self::kind(&children[0].value) == "field_ref" {
                Class::Nullable
            } else {
                Class::Other
            }
        }
        "unary" if op == "neg" && classes == [Class::Const] => Class::Const,
        "binary" if matches!(op, "add" | "sub" | "mul" | "div") && classes == [Class::Const; 2] => {
            Class::Const
        }
        "binary" if op == "mul" && within(&[Class::Const, Class::Nullable]) => Class::Nullable,
        "binary" if matches!(op, "add" | "sub") && within(&[Class::Const, Class::Dense]) => {
            Class::Dense
        }
        _ => Class::Other,
    }
}

fn node(
    kind: &str,
    value: Value,
    data_type: &str,
    name: &str,
    entity: &str,
    op: &str,
    children: Vec<Node>,
) -> Lowered<Node> {
    let height = children.iter().map(|child| child.height).max().unwrap_or(0) + 1;
    if height > TREE_DEPTH {
        return Err(Fail::Unsupported);
    }
    let class = class_of(kind, &value, name, op, &children);
    let mut shell = json!({"kind":kind,"value":value,"data_type":data_type,"name":name,"entity":entity,
                           "op":op,"distinct":false,"children":[]});
    let bytes = encoded_len(&shell)?
        + children.iter().map(|child| child.bytes).sum::<usize>()
        + children.len().saturating_sub(1);
    let size = 1 + children.iter().map(|child| child.size).sum::<usize>();
    shell["children"] = Value::Array(children.into_iter().map(|child| child.value).collect());
    Ok(Node {
        value: shell,
        height,
        size,
        bytes,
        class,
        column_type: ColumnType::Unknown,
    })
}

fn literal(value: Value, data_type: &str) -> Lowered<Node> {
    node("literal", value, data_type, "", "", "", Vec::new())
}

fn blank() -> Lowered<Node> {
    literal(Value::Null, "unknown")
}

fn binary(op: &str, left: Node, right: Node) -> Lowered<Node> {
    node(
        "binary",
        Value::Null,
        "unknown",
        "",
        "",
        op,
        vec![left, right],
    )
}

fn kind(value: &Value) -> &str {
    value.get("kind").and_then(Value::as_str).unwrap_or("")
}

enum Plan<'a> {
    Use(&'a Node),
    Zero,
    Blank,
    Make(&'static str, &'static str, Vec<Plan<'a>>),
}

struct Cost {
    size: usize,
    height: usize,
    bytes: usize,
}

impl Plan<'_> {
    fn cost(&self) -> Lowered<Cost> {
        let (shell, children) = match self {
            Plan::Use(node) => {
                return Ok(Cost {
                    size: node.size,
                    height: node.height,
                    bytes: node.bytes,
                });
            }
            Plan::Zero => (literal(json!(0), "integer")?.bytes, &[][..]),
            Plan::Blank => (blank()?.bytes, &[][..]),
            Plan::Make(kind, op, children) => (
                node(kind, Value::Null, "unknown", "", "", op, Vec::new())?.bytes,
                children.as_slice(),
            ),
        };
        let mut cost = Cost {
            size: 1,
            height: 1,
            bytes: shell + children.len().saturating_sub(1),
        };
        for child in children {
            let child = child.cost()?;
            cost.size = cost.size.saturating_add(child.size);
            cost.height = cost.height.max(child.height + 1);
            cost.bytes = cost.bytes.saturating_add(child.bytes);
        }
        Ok(cost)
    }

    fn build(&self) -> Lowered<Node> {
        match self {
            Plan::Use(node) => Ok((*node).clone()),
            Plan::Zero => literal(json!(0), "integer"),
            Plan::Blank => blank(),
            Plan::Make(kind, op, children) => {
                let built = children
                    .iter()
                    .map(Plan::build)
                    .collect::<Lowered<Vec<_>>>()?;
                node(kind, Value::Null, "unknown", "", "", op, built)
            }
        }
    }
}

fn blank_test(operand: Plan<'_>) -> Plan<'_> {
    Plan::Make("binary", "eq", vec![operand, Plan::Blank])
}

fn zero_filled(operand: &Node) -> Plan<'_> {
    Plan::Make(
        "conditional",
        "",
        vec![
            blank_test(Plan::Use(operand)),
            Plan::Zero,
            Plan::Use(operand),
        ],
    )
}

fn blank_guarded<'a>(op: &'static str, operand: &'a Node, zero_left: bool) -> Plan<'a> {
    let pair = if zero_left {
        vec![Plan::Zero, Plan::Use(operand)]
    } else {
        vec![Plan::Use(operand), Plan::Zero]
    };
    Plan::Make(
        "conditional",
        "",
        vec![
            blank_test(Plan::Use(operand)),
            Plan::Blank,
            Plan::Make("binary", op, pair),
        ],
    )
}

struct Token {
    kind: &'static str,
    text: String,
}

struct Context {
    measures: HashMap<String, String>,
    references: HashMap<(String, String), (Value, ColumnType)>,
    folds: HashMap<char, String>,
    digits: HashMap<char, char>,
    started: Instant,
    work: Cell<usize>,
    output: Cell<usize>,
}

impl Context {
    fn fold(&self, text: &str) -> String {
        let mut output = String::new();
        for character in text.chars() {
            if character.is_ascii() {
                output.push(character.to_ascii_lowercase());
            } else if let Some(folded) = self.folds.get(&character) {
                output.push_str(folded);
            } else {
                output.extend(character.to_lowercase());
            }
        }
        output
    }

    fn spend(&self) -> Lowered<()> {
        let work = self.work.get() + 1;
        self.work.set(work);
        if work > REQUEST_WORK || self.started.elapsed() >= DEADLINE {
            return Err(Fail::Exhausted);
        }
        Ok(())
    }
}

fn tokenize(text: &str, regex: &Regex, context: &Context) -> Lowered<Vec<Token>> {
    if text.len() > FORMULA_BYTES {
        return Err(Fail::Unsupported);
    }
    let mut tokens = Vec::new();
    let mut remaining = text;
    while !remaining.is_empty() {
        remaining = remaining.trim_start_matches(|character: char| {
            character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
        });
        if remaining.is_empty() {
            break;
        }
        context.spend()?;
        let captures = regex.captures(remaining).ok_or(Fail::Unsupported)?;
        let matched = captures.get(0).ok_or(Fail::Unsupported)?;
        let (name, token) = ["str", "num", "ref", "uref", "col", "id", "op"]
            .into_iter()
            .find_map(|name| captures.name(name).map(|token| (name, token.as_str())))
            .ok_or(Fail::Unsupported)?;
        if token.len() > SCALAR_BYTES || tokens.len() >= TOKENS {
            return Err(Fail::Unsupported);
        }
        tokens.push(Token {
            kind: name,
            text: token.to_owned(),
        });
        remaining = &remaining[matched.end()..];
    }
    Ok(tokens)
}

struct Parser<'a> {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
    visits: usize,
    context: &'a Context,
}

impl Parser<'_> {
    fn peek(&self, text: &str) -> bool {
        self.tokens
            .get(self.pos)
            .is_some_and(|token| token.text == text && token.kind == "op")
    }

    fn expression(&mut self) -> Lowered<Node> {
        let mut left = self.additive()?;
        while self.peek("&") {
            self.pos += 1;
            let right = self.additive()?;
            left = binary("concat", left, right)?;
        }
        Ok(left)
    }

    fn additive(&mut self) -> Lowered<Node> {
        let mut left = self.multiplicative()?;
        while self.peek("+") || self.peek("-") {
            let op = if self.peek("+") { "add" } else { "sub" };
            self.pos += 1;
            let right = self.multiplicative()?;
            left = self.arithmetic(op, left, right)?;
        }
        Ok(left)
    }

    fn arithmetic(&self, op: &'static str, left: Node, right: Node) -> Lowered<Node> {
        self.context.spend()?;
        let dense = |class: Class| matches!(class, Class::Const | Class::Dense);
        let (lc, rc) = (left.class, right.class);
        if lc == Class::Other || rc == Class::Other || (dense(lc) && dense(rc)) {
            return binary(op, left, right);
        }
        if lc == Class::Blank && rc == Class::Blank {
            return blank();
        }
        let (plan, class) = if lc == Class::Blank && dense(rc) {
            (
                Plan::Make("binary", op, vec![Plan::Zero, Plan::Use(&right)]),
                None,
            )
        } else if lc == Class::Blank {
            (blank_guarded(op, &right, true), Some(Class::Nullable))
        } else if rc == Class::Blank && dense(lc) {
            (
                Plan::Make("binary", op, vec![Plan::Use(&left), Plan::Zero]),
                None,
            )
        } else if rc == Class::Blank {
            (blank_guarded(op, &left, false), Some(Class::Nullable))
        } else if dense(lc) {
            (
                Plan::Make("binary", op, vec![Plan::Use(&left), zero_filled(&right)]),
                None,
            )
        } else if dense(rc) {
            (
                Plan::Make("binary", op, vec![zero_filled(&left), Plan::Use(&right)]),
                None,
            )
        } else {
            let filled = Plan::Make("binary", op, vec![Plan::Use(&left), zero_filled(&right)]);
            let guarded = blank_guarded(op, &right, true);
            (
                Plan::Make(
                    "conditional",
                    "",
                    vec![blank_test(Plan::Use(&left)), guarded, filled],
                ),
                Some(Class::Nullable),
            )
        };
        let cost = plan.cost()?;
        if cost.size > VISITS || cost.height > TREE_DEPTH {
            return Err(Fail::Unsupported);
        }
        if cost.bytes > OUTPUT_BYTES.saturating_sub(self.context.output.get()) {
            return Err(Fail::Exhausted);
        }
        let mut built = plan.build()?;
        if let Some(class) = class {
            built.class = class;
        }
        Ok(built)
    }

    fn multiplicative(&mut self) -> Lowered<Node> {
        let mut left = self.primary()?;
        while self.peek("*") || self.peek("/") {
            let op = if self.peek("*") { "mul" } else { "div" };
            self.pos += 1;
            let right = self.primary()?;
            left = binary(op, left, right)?;
        }
        Ok(left)
    }

    fn primary(&mut self) -> Lowered<Node> {
        self.context.spend()?;
        self.visits += 1;
        self.depth += 1;
        if self.depth > PARSE_DEPTH || self.visits > VISITS {
            return Err(Fail::Unsupported);
        }
        let result = self.primary_inner();
        self.depth -= 1;
        result
    }

    fn primary_inner(&mut self) -> Lowered<Node> {
        if self.peek("(") {
            self.pos += 1;
            let inner = self.expression()?;
            self.close()?;
            return Ok(inner);
        }
        if self.peek("-") {
            self.pos += 1;
            let inner = self.primary()?;
            return node("unary", Value::Null, "unknown", "", "", "neg", vec![inner]);
        }
        let token = self.tokens.get(self.pos).ok_or(Fail::Unsupported)?;
        let token_kind = token.kind;
        let text = token.text.clone();
        self.pos += 1;
        if token_kind == "id" && self.peek("(") {
            self.pos += 1;
            return self.function(&text);
        }
        match token_kind {
            "str" => literal(
                json!(text[1..text.len() - 1].replace("\"\"", "\"")),
                "string",
            ),
            "num" => self.number(&text),
            "id" => match text.to_ascii_uppercase().as_str() {
                "TRUE" => literal(json!(true), "boolean"),
                "FALSE" => literal(json!(false), "boolean"),
                "BLANK" | "NULL" => blank(),
                _ => Err(Fail::Unsupported),
            },
            "col" => {
                let name = &text[1..text.len() - 1];
                if let Some(measure) = self.context.measures.get(&self.context.fold(name)) {
                    node(
                        "measure_ref",
                        Value::Null,
                        "unknown",
                        measure,
                        "",
                        "",
                        Vec::new(),
                    )
                } else {
                    node(
                        "field_ref",
                        Value::Null,
                        "unknown",
                        name,
                        "",
                        "",
                        Vec::new(),
                    )
                }
            }
            "ref" | "uref" => self.reference(token_kind, &text),
            _ => Err(Fail::Unsupported),
        }
    }

    fn number(&self, text: &str) -> Lowered<Node> {
        let normalized: String = text
            .chars()
            .map(|character| {
                self.context
                    .digits
                    .get(&character)
                    .copied()
                    .unwrap_or(character)
            })
            .collect();
        if normalized.contains('.') {
            let number = normalized.parse::<f64>().map_err(|_| Fail::Unsupported)?;
            if !number.is_finite() {
                return Err(Fail::Unsupported);
            }
            return literal(json!(number), "decimal");
        }
        let trimmed = normalized.trim_start_matches('0');
        if trimmed.len() > 19 {
            return Err(Fail::Unsupported);
        }
        let whole = if trimmed.is_empty() {
            0
        } else {
            trimmed.parse::<i128>().map_err(|_| Fail::Unsupported)?
        };
        if whole > WHOLE_MAX {
            return Err(Fail::Unsupported);
        }
        literal(
            json!(i64::try_from(whole).map_err(|_| Fail::Unsupported)?),
            "integer",
        )
    }

    fn reference(&self, token_kind: &str, text: &str) -> Lowered<Node> {
        let split = if token_kind == "ref" {
            let bytes = text.as_bytes();
            let mut index = 1;
            loop {
                if index >= bytes.len() {
                    return Err(Fail::Unsupported);
                }
                if bytes[index] == b'\'' {
                    if bytes.get(index + 1) == Some(&b'\'') {
                        index += 2;
                        continue;
                    }
                    break index + 1;
                }
                index += 1;
            }
        } else {
            text.find('[').ok_or(Fail::Unsupported)?
        };
        let raw_table = &text[..split];
        let table = if raw_table.starts_with('\'') {
            raw_table[1..raw_table.len() - 1].replace("''", "'")
        } else {
            raw_table.to_owned()
        };
        let name = &text[split + 1..text.len() - 1];
        let (value, column_type) = self
            .context
            .references
            .get(&(self.context.fold(&table), self.context.fold(name)))
            .ok_or(Fail::Unsupported)?;
        Ok(Node {
            value: value.clone(),
            height: 1,
            size: 1,
            bytes: encoded_len(value)?,
            column_type: *column_type,
            class: if kind(value) == "measure_ref" {
                Class::Reference
            } else {
                Class::Other
            },
        })
    }

    fn close(&mut self) -> Lowered<()> {
        if !self.peek(")") {
            return Err(Fail::Unsupported);
        }
        self.pos += 1;
        Ok(())
    }

    fn function(&mut self, name: &str) -> Lowered<Node> {
        let mut args = Vec::new();
        if !self.peek(")") {
            args.push(self.expression()?);
            while self.peek(",") {
                self.pos += 1;
                args.push(self.expression()?);
            }
        }
        self.close()?;
        let upper = name.to_ascii_uppercase();
        match upper.as_str() {
            "TRUE" | "FALSE" if args.is_empty() => literal(json!(upper == "TRUE"), "boolean"),
            "BLANK" if args.is_empty() => blank(),
            "ISBLANK" if args.len() == 1 => {
                if !matches!(kind(&args[0].value), "literal" | "field_ref") {
                    return Err(Fail::Unsupported);
                }
                let operand = args.remove(0);
                binary("eq", operand, blank()?)
            }
            "SWITCH" => lower_switch(args),
            "COUNT" | "COUNTA" | "COUNTBLANK" if args.len() == 1 => {
                lower_count(&upper, args.remove(0))
            }
            "SUM" | "AVERAGE" | "AVG" | "MIN" | "MAX" => {
                if args.len() != 1 || kind(&args[0].value) != "field_ref" {
                    return Err(Fail::Unsupported);
                }
                let agg = match upper.as_str() {
                    "AVERAGE" | "AVG" => "avg",
                    "SUM" => "sum",
                    "MIN" => "min",
                    _ => "max",
                };
                node("agg", Value::Null, "unknown", agg, "", "", args)
            }
            _ => Err(Fail::Unsupported),
        }
    }
}

fn lower_count(name: &str, field: Node) -> Lowered<Node> {
    let blanks = name == "COUNTBLANK";
    if kind(&field.value) != "field_ref"
        || (name != "COUNTA" && field.column_type == ColumnType::Unknown)
        || (name == "COUNT" && field.column_type == ColumnType::Boolean)
    {
        return Err(Fail::Unsupported);
    }
    let missing = if blanks && field.column_type == ColumnType::Text {
        let null = binary("eq", field.clone(), blank()?)?;
        let empty = binary("eq", field, literal(json!(""), "string")?)?;
        binary("or", null, empty)?
    } else {
        binary("eq", field, blank()?)?
    };
    let one = literal(json!(1), "integer")?;
    let branches = if blanks {
        vec![missing, one, blank()?]
    } else {
        vec![missing, blank()?, one]
    };
    let indicator = node("conditional", Value::Null, "unknown", "", "", "", branches)?;
    node(
        "agg",
        Value::Null,
        "unknown",
        "sum",
        "",
        "",
        vec![indicator],
    )
}

fn lower_switch(mut args: Vec<Node>) -> Lowered<Node> {
    if args.len() < 3 || kind(&args[0].value) != "literal" || args[0].value["value"] != true {
        return Err(Fail::Unsupported);
    }
    args.remove(0);
    let mut fallback = if args.len() % 2 == 1 {
        args.pop().ok_or(Fail::Unsupported)?
    } else {
        blank()?
    };
    while !args.is_empty() {
        let result = args.pop().ok_or(Fail::Unsupported)?;
        let condition = args.pop().ok_or(Fail::Unsupported)?;
        fallback = node(
            "conditional",
            Value::Null,
            "unknown",
            "",
            "",
            "",
            vec![condition, result, fallback],
        )?;
    }
    Ok(fallback)
}

#[derive(Clone, Debug, PartialEq)]
enum Number {
    Whole(i128),
    Real(f64),
}

#[derive(Debug, PartialEq)]
enum Sort {
    Number(Number),
    Text(String),
    Boolean,
    Blank,
    Scalar,
    Dense,
    NumericOrBlank,
    Predicate,
    Switch(Option<String>),
}

fn whole(value: i128) -> Option<Number> {
    (WHOLE_MIN..=WHOLE_MAX)
        .contains(&value)
        .then_some(Number::Whole(value))
}

fn real(value: f64) -> Option<Number> {
    value.is_finite().then_some(Number::Real(value))
}

fn as_real(value: &Number) -> f64 {
    match value {
        Number::Whole(number) => *number as f64,
        Number::Real(number) => *number,
    }
}

fn fold(op: &str, left: &Number, right: &Number) -> Option<Number> {
    if op == "div" {
        if as_real(right) == 0.0 {
            return None;
        }
        if let (Number::Whole(a), Number::Whole(b)) = (left, right)
            && a.abs().max(b.abs()) > EXACT_DOUBLE_INTEGER
        {
            return None;
        }
        return real(as_real(left) / as_real(right));
    }
    if let (Number::Whole(a), Number::Whole(b)) = (left, right) {
        return whole(match op {
            "add" => a.checked_add(*b)?,
            "sub" => a.checked_sub(*b)?,
            "mul" => a.checked_mul(*b)?,
            _ => return None,
        });
    }
    let (a, b) = (as_real(left), as_real(right));
    real(match op {
        "add" => a + b,
        "sub" => a - b,
        "mul" => a * b,
        _ => return None,
    })
}

fn switch_type(value: &Value, sort: Sort) -> Result<Option<String>, ()> {
    match sort {
        Sort::Switch(result) => Ok(result),
        _ if kind(value) == "literal" => Ok(if value["value"].is_null() {
            None
        } else {
            Some(value["data_type"].as_str().ok_or(())?.to_owned())
        }),
        _ => Err(()),
    }
}

fn is_zero(value: &Value) -> bool {
    kind(value) == "literal"
        && value["data_type"] == "integer"
        && value["value"].is_number()
        && value["value"].as_i64() == Some(0)
}

fn is_blank(value: &Value) -> bool {
    kind(value) == "literal" && value["value"].is_null() && value["data_type"] == "unknown"
}

fn blank_tested(value: &Value) -> Option<&Value> {
    let children = value["children"].as_array()?;
    (kind(value) == "binary"
        && value["op"] == "eq"
        && children.len() == 2
        && is_blank(&children[1]))
    .then(|| &children[0])
}

fn count_indicator(value: &Value) -> bool {
    let Some([condition, missing, present]) = value["children"].as_array().map(Vec::as_slice)
    else {
        return false;
    };
    let text = kind(condition) == "binary" && condition["op"] == "or";
    let test = if text {
        &condition["children"][0]
    } else {
        condition
    };
    let Some(field) = blank_tested(test).filter(|field| kind(field) == "field_ref") else {
        return false;
    };
    if text {
        let empty = &condition["children"][1];
        if kind(empty) != "binary"
            || empty["op"] != "eq"
            || empty["children"][0] != *field
            || kind(&empty["children"][1]) != "literal"
            || empty["children"][1]["value"] != ""
        {
            return false;
        }
    }
    let one = |v: &Value| kind(v) == "literal" && v["data_type"] == "integer" && v["value"] == 1;
    (one(missing) && is_blank(present)) || (!text && is_blank(missing) && one(present))
}

fn nullable_operand(value: &Value) -> Result<bool, ()> {
    if kind(value) == "measure_ref" {
        return Ok(true);
    }
    Ok(classify(value)? == Sort::NumericOrBlank)
}

fn is_zero_filled(value: &Value, operand: &Value) -> bool {
    kind(value) == "conditional"
        && blank_tested(&value["children"][0]) == Some(operand)
        && is_zero(&value["children"][1])
        && value["children"][2] == *operand
}

fn is_blank_guarded(value: &Value, op: &str, operand: &Value, zero_left: bool) -> bool {
    let computed = &value["children"][2];
    let (zero, kept) = if zero_left { (0, 1) } else { (1, 0) };
    kind(value) == "conditional"
        && is_blank(&value["children"][1])
        && blank_tested(&value["children"][0]) == Some(operand)
        && kind(computed) == "binary"
        && computed["op"] == op
        && is_zero(&computed["children"][zero])
        && computed["children"][kept] == *operand
}

fn template(value: &Value) -> Result<Option<Sort>, ()> {
    let Some(tested) = blank_tested(&value["children"][0]) else {
        return Ok(None);
    };
    if !nullable_operand(tested)? {
        return Ok(None);
    }
    let (when_blank, otherwise) = (&value["children"][1], &value["children"][2]);
    if is_zero(when_blank) && otherwise == tested {
        return Ok(Some(Sort::Dense));
    }
    let op = if kind(otherwise) == "binary" {
        otherwise["op"].as_str().unwrap_or("")
    } else {
        ""
    };
    if !matches!(op, "add" | "sub") {
        return Err(());
    }
    if is_blank(when_blank)
        && (is_blank_guarded(value, op, tested, true) || is_blank_guarded(value, op, tested, false))
    {
        return Ok(Some(Sort::NumericOrBlank));
    }
    let right = &otherwise["children"][1];
    if kind(right) != "conditional" || otherwise["children"][0] != *tested {
        return Err(());
    }
    let operand = blank_tested(&right["children"][0]).ok_or(())?;
    if !is_zero_filled(right, operand)
        || !is_blank_guarded(when_blank, op, operand, true)
        || !nullable_operand(operand)?
    {
        return Err(());
    }
    Ok(Some(Sort::NumericOrBlank))
}

fn classify(value: &Value) -> Result<Sort, ()> {
    let literal_value = &value["value"];
    if kind(value) == "conditional"
        && let Some(sort) = template(value)?
    {
        return Ok(sort);
    }
    match kind(value) {
        "literal" => {
            return match literal_value {
                Value::Null => Ok(Sort::Blank),
                Value::Bool(_) => Ok(Sort::Boolean),
                Value::String(text) => Ok(Sort::Text(text.clone())),
                Value::Number(number) => {
                    if value["data_type"] == "integer" {
                        let parsed = number.as_i64().ok_or(())?;
                        Ok(Sort::Number(whole(i128::from(parsed)).ok_or(())?))
                    } else {
                        Ok(Sort::Number(real(number.as_f64().ok_or(())?).ok_or(())?))
                    }
                }
                _ => Err(()),
            };
        }
        "field_ref" | "measure_ref" => return Ok(Sort::Scalar),
        "agg" => {
            let operand = &value["children"][0];
            if value["name"] == "sum" && kind(operand) == "conditional" && count_indicator(operand)
            {
                return Ok(Sort::NumericOrBlank);
            }
            if kind(&value["children"][0]) != "field_ref" {
                return Err(());
            }
            return Ok(match value["name"].as_str() {
                Some("sum" | "avg") => Sort::NumericOrBlank,
                Some("min" | "max") => Sort::Scalar,
                _ => return Err(()),
            });
        }
        _ => {}
    }
    let children = value["children"].as_array().ok_or(())?;
    let mut sorts = Vec::new();
    for child in children {
        sorts.push(classify(child)?);
    }
    let op = value["op"].as_str().ok_or(())?;
    match (kind(value), op, sorts.as_slice()) {
        ("unary", "neg", [Sort::Number(number)]) => Ok(Sort::Number(match number {
            Number::Whole(number) => whole(-number).ok_or(())?,
            Number::Real(number) => Number::Real(-number),
        })),
        ("conditional", _, [condition, _, _]) => {
            if !matches!(condition, Sort::Boolean | Sort::Predicate)
                || kind(&children[1]) != "literal"
            {
                return Err(());
            }
            let mut sorts = sorts.into_iter().skip(1);
            let result = switch_type(&children[1], sorts.next().ok_or(())?)?;
            let fallback = switch_type(&children[2], sorts.next().ok_or(())?)?;
            if result.is_some() && fallback.is_some() && result != fallback {
                return Err(());
            }
            Ok(Sort::Switch(result.or(fallback)))
        }
        ("binary", "eq", [_, Sort::Blank]) => {
            if matches!(kind(&children[0]), "literal" | "field_ref") {
                Ok(Sort::Predicate)
            } else {
                Err(())
            }
        }
        ("binary", "concat", [left, right]) => {
            let mut text = String::new();
            for sort in [left, right] {
                match sort {
                    Sort::Text(value) => text.push_str(value),
                    Sort::Number(Number::Whole(value)) => text.push_str(&value.to_string()),
                    _ => return Err(()),
                }
            }
            Ok(Sort::Text(text))
        }
        ("binary", _, [Sort::Number(left), Sort::Number(right)]) => {
            Ok(Sort::Number(fold(op, left, right).ok_or(())?))
        }
        (
            "binary",
            "add" | "sub",
            [Sort::Number(_) | Sort::Dense, Sort::Number(_) | Sort::Dense],
        ) => Ok(Sort::Dense),
        (
            "binary",
            "mul",
            [
                Sort::Number(_) | Sort::NumericOrBlank,
                Sort::Number(_) | Sort::NumericOrBlank,
            ],
        ) => Ok(Sort::NumericOrBlank),
        _ => Err(()),
    }
}

fn scalar(text: &Value) -> Result<&str, ()> {
    let text = text.as_str().ok_or(())?;
    if text.len() > SCALAR_BYTES {
        return Err(());
    }
    Ok(text)
}

fn count_nodes(value: &Value) -> Result<usize, ()> {
    let mut pending = vec![(value, 1)];
    let mut visits = 0;
    while let Some((current, depth)) = pending.pop() {
        visits += 1;
        if visits > VISITS || depth > TREE_DEPTH {
            return Err(());
        }
        if let Some(children) = current.get("children").and_then(Value::as_array) {
            pending.extend(children.iter().map(|child| (child, depth + 1)));
        }
    }
    Ok(visits)
}

fn lower(text: &str, regex: &Regex, context: &Context) -> Lowered<Value> {
    let tokens = tokenize(text, regex, context)?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
        visits: 0,
        context,
    };
    let result = parser.expression()?;
    if parser.pos != parser.tokens.len() {
        return Err(Fail::Unsupported);
    }
    count_nodes(&result.value).map_err(|()| Fail::Unsupported)?;
    classify(&result.value).map_err(|()| Fail::Unsupported)?;
    Ok(result.value)
}

fn token_regex() -> Result<Regex, regex::Error> {
    Regex::new(
        r#"^(?:(?P<str>"(?:[^"]|"")*")|(?P<num>\d+\.\d+|\.\d+|\d+)|(?P<ref>'(?:''|[^'])*'\[[^\]]+\])|(?P<uref>[A-Za-z_][A-Za-z0-9_]*\[[^\]]+\])|(?P<col>\[[^\]]+\])|(?P<id>[A-Za-z_][A-Za-z0-9_]*)|(?P<op>[+\-*/&(),]))"#,
    )
}

fn compile(request: Value) -> Result<Value, ()> {
    let object = request.as_object().ok_or(())?;
    if object.len() != 6 || request["protocol"] != PROTOCOL {
        return Err(());
    }
    let expressions = request["expressions"].as_array().ok_or(())?;
    let measures = request["measures"].as_object().ok_or(())?;
    let references = request["references"].as_array().ok_or(())?;
    let folds = request["case_folds"].as_object().ok_or(())?;
    let digits = request["decimal_digits"].as_object().ok_or(())?;
    if expressions.len() > EXPRESSIONS
        || measures.len() > REFERENCES
        || references.len() > REFERENCES
        || folds.len() > 65536
        || digits.len() > 1024
    {
        return Err(());
    }
    let mut context = Context {
        measures: HashMap::new(),
        references: HashMap::new(),
        folds: HashMap::new(),
        digits: HashMap::new(),
        started: Instant::now(),
        work: Cell::new(0),
        output: Cell::new(128),
    };
    for (key, value) in measures {
        scalar(&json!(key))?;
        context
            .measures
            .insert(key.clone(), scalar(value)?.to_owned());
    }
    for entry in references {
        let parts = entry.as_array().ok_or(())?;
        if parts.len() != 3 {
            return Err(());
        }
        let table = scalar(&parts[0])?.to_owned();
        let name = scalar(&parts[1])?.to_owned();
        let expression = &parts[2];
        if expression.as_object().ok_or(())?.len() != 8
            || !matches!(kind(expression), "field_ref" | "measure_ref")
            || !expression["value"].is_null()
            || expression["distinct"] != false
            || expression["children"] != json!([])
            || expression["op"] != ""
        {
            return Err(());
        }
        scalar(&expression["name"])?;
        scalar(&expression["entity"])?;
        let column_type = match (kind(expression), scalar(&expression["data_type"])?) {
            (_, "unknown") | ("field_ref", "variant" | "binary") => ColumnType::Unknown,
            ("field_ref", "string") => ColumnType::Text,
            ("field_ref", "boolean") => ColumnType::Boolean,
            ("field_ref", "integer" | "decimal" | "date" | "datetime" | "time") => {
                ColumnType::NumericOrDate
            }
            _ => return Err(()),
        };
        let mut reference = expression.clone();
        reference["data_type"] = json!("unknown");
        if context
            .references
            .insert((table, name), (reference, column_type))
            .is_some()
        {
            return Err(());
        }
    }
    for (key, value) in folds {
        let mut chars = key.chars();
        let character = chars.next().ok_or(())?;
        if chars.next().is_some() || scalar(value)?.chars().count() > 3 {
            return Err(());
        }
        context.folds.insert(character, scalar(value)?.to_owned());
    }
    for (key, value) in digits {
        let mut chars = key.chars();
        let character = chars.next().ok_or(())?;
        let digit = scalar(value)?;
        if chars.next().is_some() || digit.len() != 1 || !digit.as_bytes()[0].is_ascii_digit() {
            return Err(());
        }
        context
            .digits
            .insert(character, digit.chars().next().ok_or(())?);
    }
    let regex = token_regex().map_err(|_| ())?;
    let mut results = Vec::new();
    let mut visits = 0;
    for text in expressions {
        match lower(text.as_str().ok_or(())?, &regex, &context) {
            Ok(expression) => {
                visits += count_nodes(&expression)?;
                if visits > MODEL_VISITS {
                    return Err(());
                }
                let encoded = serde_json::to_vec(&expression).map_err(|_| ())?.len();
                context.output.set(context.output.get() + encoded + 64);
                if context.output.get() > OUTPUT_BYTES {
                    return Err(());
                }
                results.push(json!({"status":"ok","expression":expression}));
            }
            Err(Fail::Unsupported) => {
                context.output.set(context.output.get() + 64);
                results.push(json!({"status":"unsupported","code":"unrepresentable"}));
            }
            Err(Fail::Exhausted) => return Err(()),
        }
    }
    Ok(json!({"protocol":PROTOCOL,"results":results}))
}

fn run() -> Result<(), ()> {
    let mut input = Vec::new();
    io::stdin()
        .take(INPUT_BYTES + 1)
        .read_to_end(&mut input)
        .map_err(|_| ())?;
    if input.len() as u64 > INPUT_BYTES {
        return Err(());
    }
    let request = serde_json::from_slice(&input).map_err(|_| ())?;
    let response = compile(request)?;
    let output = serde_json::to_vec(&response).map_err(|_| ())?;
    if output.len() > OUTPUT_BYTES {
        return Err(());
    }
    io::stdout().write_all(&output).map_err(|_| ())
}

fn main() {
    if run().is_err() {
        eprintln!("dax_lowering_unavailable");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(data_type: &str) -> Value {
        let request = json!({
            "protocol": PROTOCOL,
            "expressions": ["COUNT(T[X])", "CountBlank('T'[X])", "COUNTA(T[X])"],
            "measures": {}, "case_folds": {}, "decimal_digits": {},
            "references": [["t", "x", {
                "kind": "field_ref", "entity": "T", "name": "X", "data_type": data_type,
                "value": null, "op": "", "children": [], "distinct": false
            }]]
        });
        compile(request).unwrap()["results"].take()
    }

    #[test]
    fn count_skips_nulls_and_countblank_counts_only_matches() {
        let results = counts("integer");
        assert_eq!(results[0], results[2]);
        for (index, matched, skipped) in [(0, 2, 1), (1, 1, 2)] {
            let sum = &results[index]["expression"];
            assert_eq!(sum["name"], "sum");
            let branches = &sum["children"][0]["children"];
            assert_eq!(blank_tested(&branches[0]).unwrap()["name"], "X");
            assert_eq!(branches[matched]["value"], 1);
            assert!(is_blank(&branches[skipped]));
        }
    }

    #[test]
    fn only_text_countblank_includes_empty_strings() {
        let results = counts("string");
        assert_eq!(results[0], results[2]);
        let test = &results[1]["expression"]["children"][0]["children"][0];
        assert_eq!(test["op"], "or");
        let field = blank_tested(&test["children"][0]).unwrap();
        let empty = &test["children"][1];
        assert_eq!(empty["op"], "eq");
        assert_eq!(&empty["children"][0], field);
        assert_eq!(empty["children"][1]["value"], "");
        assert_eq!(field["data_type"], "unknown");
    }

    #[test]
    fn unproven_count_types_stay_unsupported() {
        for data_type in ["unknown", "binary", "variant", "boolean"] {
            let results = counts(data_type);
            assert_eq!(results[0]["status"], "unsupported");
            assert_eq!(results[1]["status"] == "ok", data_type == "boolean");
            assert_eq!(results[2]["status"], "ok");
        }
    }
}
