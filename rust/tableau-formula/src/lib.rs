use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub const PROTOCOL: &str = "dataviz.tableau_formula.v1";
pub const MAX_INPUT_BYTES: u64 = 128 * 1024;
pub const OUTPUT_BYTES: usize = 1024 * 1024;
const FORMULA_BYTES: usize = 16384;
const SCALAR_BYTES: usize = 16384;
const NODES: usize = 4096;
const AST_DEPTH: usize = 512;
const NEST_DEPTH: usize = 200;
const WORK: usize = 100_000;
const DEADLINE: Duration = Duration::from_secs(4);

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
const SCALAR_FUNCS: [&str; 26] = [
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
    "date_add",
    "date_diff",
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

#[derive(Debug, PartialEq)]
enum Fail {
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
        let first = *self.bytes.get(self.pos)?;
        if !first.is_ascii_alphabetic() && first != b'_' {
            return None;
        }
        let start = self.pos;
        self.pos += 1;
        while let Some(byte) = self.bytes.get(self.pos) {
            if byte.is_ascii_alphanumeric() || *byte == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        Some(self.text[start..self.pos].to_owned())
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
        while let Some(byte) = self.bytes.get(self.pos) {
            if *byte == b']' {
                break;
            }
            self.pos += 1;
        }
        if self.bytes.get(self.pos) != Some(&b']') || self.pos == start {
            return Err(Fail::Unsupported);
        }
        let name = &self.text[start..self.pos];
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
        let mut fallback = if self.keyword_at("ELSE") {
            self.expression()?
        } else {
            self.literal(Value::Null)?
        };
        self.expect_keyword("END")?;
        for (condition, value) in branches.into_iter().rev() {
            fallback = self.node(
                "conditional",
                Value::Null,
                "unknown",
                "",
                "",
                vec![condition, value, fallback],
            )?;
        }
        Ok(fallback)
    }

    fn case_expr(&mut self) -> Parsed<Node> {
        let selector = self.expression()?;
        let mut branches = Vec::new();
        loop {
            if branches.is_empty() {
                self.expect_keyword("WHEN")?;
            } else if !self.keyword_at("WHEN") {
                break;
            }
            self.spend()?;
            let key = self.expression()?;
            self.expect_keyword("THEN")?;
            branches.push((key, self.expression()?));
        }
        let mut fallback = if self.keyword_at("ELSE") {
            self.expression()?
        } else {
            self.literal(Value::Null)?
        };
        self.expect_keyword("END")?;
        for (key, value) in branches.into_iter().rev() {
            let equals = self.binary("eq", selector.clone_value(), key)?;
            fallback = self.node(
                "conditional",
                Value::Null,
                "unknown",
                "",
                "",
                vec![equals, value, fallback],
            )?;
        }
        Ok(fallback)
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
        let mut left = self.comparison()?;
        loop {
            if !self.keyword_at("AND") {
                break;
            }
            self.spend()?;
            let right = self.comparison()?;
            left = self.binary("and", left, right)?;
        }
        Ok(left)
    }

    fn comparison(&mut self) -> Parsed<Node> {
        let left = self.sum_expr()?;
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
                self.pos += 1;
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
        self.binary(op, left, right)
    }

    fn sum_expr(&mut self) -> Parsed<Node> {
        let mut left = self.product()?;
        while let Some(byte) = self.peek() {
            if byte != b'+' && byte != b'-' {
                break;
            }
            let op = if byte == b'+' { "add" } else { "sub" };
            self.pos += 1;
            self.spend()?;
            let right = self.product()?;
            left = self.binary(op, left, right)?;
        }
        Ok(left)
    }

    fn product(&mut self) -> Parsed<Node> {
        let mut left = self.unary()?;
        while let Some(byte) = self.peek() {
            if byte != b'*' && byte != b'/' {
                break;
            }
            let op = if byte == b'*' { "mul" } else { "div" };
            self.pos += 1;
            self.spend()?;
            let right = self.unary()?;
            left = self.binary(op, left, right)?;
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
            Some(byte) if byte.is_ascii_alphabetic() || byte == b'_' => self.name_atom(),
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
            "TRUE" => return self.boolean(true),
            "FALSE" => return self.boolean(false),
            "NULL" => return self.literal(Value::Null),
            _ => {}
        }
        if !self.eat(b'(') {
            return Err(Fail::Unsupported);
        }
        self.enter()?;
        let mut args = Vec::new();
        if !self.eat(b')') {
            args.push(self.expression()?);
            while self.eat(b',') {
                args.push(self.expression()?);
            }
            if !self.eat(b')') {
                return Err(Fail::Unsupported);
            }
        }
        self.nest -= 1;
        self.function_call(&ident.to_ascii_lowercase(), args)
    }

    fn function_call(&mut self, function: &str, args: Vec<Node>) -> Parsed<Node> {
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
            if !(3..=4).contains(&args.len()) {
                return Err(Fail::Unsupported);
            }
            let condition = &args[0];
            if condition.size > 256 {
                return Err(Fail::Unsupported);
            }
            let guard = if matches!(condition.value["op"].as_str(), Some("eq" | "ne")) {
                let children = &condition.value["children"];
                if children[1]["kind"] == "literal" && children[1]["value"].is_null() {
                    None
                } else {
                    let null = self.literal(Value::Null)?;
                    let left =
                        self.binary("eq", Node::subtree(&children[0])?, null.clone_value())?;
                    let right = self.binary("eq", Node::subtree(&children[1])?, null)?;
                    Some(self.binary("or", left, right)?)
                }
            } else {
                let null = self.literal(Value::Null)?;
                Some(self.binary("eq", condition.clone_value(), null)?)
            };
            let mut args = args;
            let unknown = if args.len() == 4 { args.pop() } else { None };
            let choice = self.node("conditional", Value::Null, "unknown", "", "", args)?;
            let Some(guard) = guard else {
                return Ok(choice);
            };
            let unknown = match unknown {
                Some(x) => x,
                None => self.literal(Value::Null)?,
            };
            return self.node(
                "conditional",
                Value::Null,
                "unknown",
                "",
                "",
                vec![guard, unknown, choice],
            );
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
        if function == "isnull" {
            let [argument]: [Node; 1] = args.try_into().map_err(|_| Fail::Unsupported)?;
            let null = self.literal(Value::Null)?;
            return self.binary("eq", argument, null);
        }
        if function == "size" {
            return self.node("window", Value::Null, "unknown", "size", "", Vec::new());
        }
        if args.is_empty() {
            return Err(Fail::Unsupported);
        }
        let aggregate = match function {
            "countd" => "count_distinct",
            other => other,
        };
        if AGG_FUNCS.contains(&aggregate) {
            if args.len() > 2 {
                return Err(Fail::Unsupported);
            }
            return self.node("agg", Value::Null, "unknown", aggregate, "", args);
        }
        if let Some(window) = function.strip_prefix("window_") {
            if !WINDOW_FUNCS.contains(&window) {
                return Err(Fail::Unsupported);
            }
            return self.node("window", Value::Null, "unknown", window, "", args);
        }
        if function == "lookup" {
            return self.node("window", Value::Null, "unknown", "lookup", "", args);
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
        self.field("field_ref", &name)
    }

    fn lod_expr(&mut self) -> Parsed<Node> {
        self.enter()?;
        self.pos += 1;
        self.skip_ws();
        let kind = self.ident_here().ok_or(Fail::Unsupported)?;
        let kind = kind.to_ascii_lowercase();
        if !matches!(kind.as_str(), "fixed" | "include" | "exclude") {
            return Err(Fail::Unsupported);
        }
        self.spend()?;
        let mut fields = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'[') {
            loop {
                self.skip_ws();
                let name = self.bracket_name()?;
                fields.push(self.field("field_ref", &name)?);
                self.skip_ws();
                if self.bytes.get(self.pos) == Some(&b',') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        if !self.eat(b':') {
            return Err(Fail::Unsupported);
        }
        let body = self.expression()?;
        if !self.eat(b'}') {
            return Err(Fail::Unsupported);
        }
        self.nest -= 1;
        let mut children = vec![body];
        children.extend(fields);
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

fn strip_comments(formula: &str) -> String {
    let bytes = formula.as_bytes();
    let mut output = String::with_capacity(formula.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'/') {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\r' && bytes[index] != b'\n' {
                index += 1;
            }
        } else {
            let start = index;
            index += 1;
            while index < bytes.len() && bytes[index] & 0xc0 == 0x80 {
                index += 1;
            }
            output.push_str(&formula[start..index]);
        }
    }
    output
}

fn parse_formula(formula: &str) -> Parsed<Value> {
    if formula.len() > FORMULA_BYTES {
        return Err(Fail::Exhausted);
    }
    let mut parser = Parser {
        text: formula,
        bytes: formula.as_bytes(),
        pos: 0,
        nest: 0,
        work: 0,
        started: Instant::now(),
        output: 128,
    };
    let result = parser.expression()?;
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
        if object.len() != 2 || request["protocol"] != PROTOCOL {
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
        parse_formula(cleaned)
    };
    let response = match run() {
        Ok(expression) => json!({"protocol":PROTOCOL,"status":"ok","expression":expression}),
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
