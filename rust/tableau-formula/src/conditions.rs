use super::{Fail, Node, Parsed, Parser, is_null};
use serde_json::Value;
use std::cmp::Ordering;

const EARLIEST_BLANK_DATE: &str = "1899-12-30";

pub(super) enum Doubt {
    Never,
    When(Node),
    Mixed,
}

fn text<'a>(node: &'a Value, key: &str) -> &'a str {
    node[key].as_str().unwrap_or_default()
}

fn children(node: &Value) -> &[Value] {
    node["children"].as_array().map_or(&[], Vec::as_slice)
}

fn merge<'a>(mut all: Vec<&'a Value>, more: Vec<&'a Value>) -> Vec<&'a Value> {
    for item in more {
        if !all.contains(&item) {
            all.push(item);
        }
    }
    all
}

fn any_missing(node: &Value) -> Vec<&Value> {
    children(node)
        .iter()
        .fold(Vec::new(), |all, child| merge(all, missing(child)))
}

fn missing(node: &Value) -> Vec<&Value> {
    let name = text(node, "name");
    match text(node, "kind") {
        "literal" if !node["value"].is_null() => Vec::new(),
        "parameter_ref" => Vec::new(),
        "unary" => any_missing(node),
        "binary" => match (text(node, "op"), children(node)) {
            ("add" | "sub" | "mul" | "concat", _) => any_missing(node),
            ("div" | "mod", [_, divisor])
                if divisor["value"]
                    .as_f64()
                    .is_some_and(|divisor| divisor != 0.0) =>
            {
                any_missing(node)
            }
            ("div" | "mod", _) => vec![node],
            _ => Vec::new(),
        },
        "agg" if name.starts_with("count") => Vec::new(),
        "window" if name == "size" => Vec::new(),
        "func" => match name {
            "today" | "now" | "is_blank" => Vec::new(),
            "coalesce" if children(node).iter().any(|child| missing(child).is_empty()) => {
                Vec::new()
            }
            "abs" | "round" | "floor" | "ceil" | "lower" | "upper" | "trim" | "substring"
            | "length" | "year" | "quarter" | "month" | "day" | "hour" | "minute" | "second"
            | "date_add" | "date_diff" | "date_trunc" | "to_string" => any_missing(node),
            _ => vec![node],
        },
        _ => vec![node],
    }
}

fn is_test(node: &Value) -> bool {
    match text(node, "kind") {
        "binary" => matches!(
            text(node, "op"),
            "eq" | "ne" | "lt" | "le" | "gt" | "ge" | "and" | "or"
        ),
        "unary" => text(node, "op") == "not",
        "func" => text(node, "name") == "contains",
        _ => false,
    }
}

fn opposite(op: &str) -> &'static str {
    if op == "and" { "or" } else { "and" }
}

fn decides(test: &Value, op: &str, item: &Value) -> bool {
    match (text(test, "op"), children(test)) {
        ("eq", [tested, other]) => op == "or" && is_null(other) && tested == item,
        ("not", [inner]) => decides(inner, opposite(op), item),
        (joined, [left, right]) if joined == op => {
            decides(left, op, item) || decides(right, op, item)
        }
        _ => false,
    }
}

fn settled(test: &Value) -> Option<Vec<&Value>> {
    if is_null(test) {
        return None;
    }
    match (text(test, "op"), children(test)) {
        ("eq", [_, other]) if is_null(other) => Some(Vec::new()),
        ("not", [inner]) => settled(inner),
        (op @ ("and" | "or"), [left, right]) => {
            let (first, second) = (settled(left)?, settled(right)?);
            if first.len() == second.len() && first.iter().all(|item| second.contains(item)) {
                return Some(first);
            }
            let is_decided = (first.is_empty()
                && second.iter().all(|item| decides(left, op, item)))
                || (second.is_empty() && first.iter().all(|item| decides(right, op, item)));
            is_decided.then(Vec::new)
        }
        _ if is_test(test) => Some(any_missing(test)),
        _ => Some(missing(test)),
    }
}

fn stays_blank(node: &Value) -> bool {
    if let [only] = missing(node).as_slice()
        && *only == node
    {
        return true;
    }
    text(node, "kind") == "func"
        && matches!(
            text(node, "name"),
            "abs" | "round" | "lower" | "upper" | "trim" | "substring" | "to_string"
        )
        && children(node).first().is_some_and(stays_blank)
}

fn blank_order(literal: &Value) -> Option<Ordering> {
    match &literal["value"] {
        Value::String(value) if literal["data_type"] == "unknown" => Some("".cmp(value.as_str())),
        Value::String(value) => Some(EARLIEST_BLANK_DATE.cmp(value.as_str())),
        Value::Bool(value) => Some(false.cmp(value)),
        value => 0.0_f64.partial_cmp(&value.as_f64()?),
    }
}

fn holds_when_blank(op: &str, left: &Value, right: &Value) -> bool {
    let order = match (text(left, "kind"), text(right, "kind")) {
        (_, "literal") if stays_blank(left) => blank_order(right),
        ("literal", _) if stays_blank(right) => blank_order(left).map(Ordering::reverse),
        _ => None,
    };
    order.is_none_or(|order| match op {
        "eq" => order.is_eq(),
        "lt" => order.is_lt(),
        "le" => order.is_le(),
        "gt" => order.is_gt(),
        "ge" => order.is_ge(),
        _ => true,
    })
}

fn may_hold_when_missing(test: &Value) -> bool {
    match (text(test, "op"), children(test)) {
        ("and", [left, right]) => may_hold_when_missing(left) && may_hold_when_missing(right),
        ("or", [left, right]) => may_hold_when_missing(left) || may_hold_when_missing(right),
        ("not", _) => true,
        (op @ ("eq" | "ne" | "lt" | "le" | "gt" | "ge"), [left, right]) => {
            holds_when_blank(op, left, right)
        }
        _ => false,
    }
}

impl Parser<'_> {
    fn null_check(&mut self, op: &str, tested: &Value) -> Parsed<Node> {
        let null = self.literal(Value::Null)?;
        self.binary(op, Node::subtree(tested)?, null)
    }

    pub(super) fn compared(&mut self, op: &str, left: Node, right: Node) -> Parsed<Node> {
        if is_null(&left.value) || is_null(&right.value) {
            return self.literal(Value::Null);
        }
        self.binary(op, left, right)
    }

    pub(super) fn decided(&mut self, test: &Value, wanted: bool) -> Parsed<Node> {
        if is_null(test) {
            return self.boolean(false);
        }
        if text(test, "op") == "not"
            && let [inner] = children(test)
        {
            return self.decided(inner, !wanted);
        }
        let Some(checks) = settled(test) else {
            let [left, right] = children(test) else {
                return Err(Fail::Unsupported);
            };
            let op = text(test, "op");
            let left = self.decided(left, wanted)?;
            let right = self.decided(right, wanted)?;
            return self.binary(if wanted { op } else { opposite(op) }, left, right);
        };
        let mut result = Node::subtree(test)?;
        if wanted && !may_hold_when_missing(test) {
            return Ok(result);
        }
        if !wanted {
            result = self.node("unary", Value::Null, "unknown", "", "not", vec![result])?;
        }
        for tested in checks.into_iter().rev() {
            let present = self.null_check("ne", tested)?;
            result = self.binary("and", present, result)?;
        }
        Ok(result)
    }

    pub(super) fn doubt(&mut self, test: &Value) -> Parsed<Doubt> {
        let Some(checks) = settled(test) else {
            return Ok(Doubt::Mixed);
        };
        let mut guard: Option<Node> = None;
        for tested in checks {
            let check = self.null_check("eq", tested)?;
            guard = Some(match guard {
                Some(before) => self.binary("or", before, check)?,
                None => check,
            });
        }
        Ok(guard.map_or(Doubt::Never, Doubt::When))
    }

    pub(super) fn value(&mut self, node: Node) -> Parsed<Node> {
        if !is_test(&node.value) {
            return Ok(node);
        }
        match self.doubt(&node.value)? {
            Doubt::Never => Ok(node),
            Doubt::When(guard) => {
                let unknown = self.literal(Value::Null)?;
                self.conditional(guard, unknown, node)
            }
            Doubt::Mixed => {
                let holds = self.decided(&node.value, true)?;
                let fails = self.decided(&node.value, false)?;
                let (yes, no) = (self.boolean(true)?, self.boolean(false)?);
                let unknown = self.literal(Value::Null)?;
                let otherwise = self.conditional(fails, no, unknown)?;
                self.conditional(holds, yes, otherwise)
            }
        }
    }

    pub(super) fn operand(&mut self) -> Parsed<Node> {
        let node = self.expression()?;
        self.value(node)
    }

    pub(super) fn iif(&mut self, args: Vec<Node>) -> Parsed<Node> {
        let mut args = args.into_iter();
        let mut next = || args.next().ok_or(Fail::Unsupported);
        let (condition, yes, no) = (next()?, next()?, next()?);
        let unknown = match args.next() {
            Some(unknown) => unknown,
            None => self.literal(Value::Null)?,
        };
        if args.next().is_some() || condition.size > 256 {
            return Err(Fail::Unsupported);
        }
        if is_null(&condition.value) {
            return Ok(unknown);
        }
        match self.doubt(&condition.value)? {
            Doubt::Never => self.conditional(condition, yes, no),
            Doubt::When(guard) => {
                let choice = self.conditional(condition, yes, no)?;
                self.conditional(guard, unknown, choice)
            }
            Doubt::Mixed => {
                let holds = self.decided(&condition.value, true)?;
                let fails = self.decided(&condition.value, false)?;
                let otherwise = self.conditional(fails, no, unknown)?;
                self.conditional(holds, yes, otherwise)
            }
        }
    }
}
