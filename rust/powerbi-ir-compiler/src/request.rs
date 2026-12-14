use crate::dax::{Expr, MAX_MODEL_VISITS, json_to_expr};
use crate::py::{Fail, Res, Tables, Work, reject, truthy};
use serde_json::{Map, Value};
use std::collections::HashMap;

pub const MAX_AST_NODES: usize = 100_000;
pub const MAX_AST_DEPTH: usize = 64;

pub struct AstNode {
    pub kind: String,
    pub origin_tag: String,
    pub name: String,
    pub attrs: Map<String, Value>,
    pub raw_expression: Value,
    pub children: Vec<usize>,
}

impl AstNode {
    pub fn attr_truthy(&self, key: &str) -> bool {
        self.attrs.get(key).is_some_and(truthy)
    }

    pub fn attr_str_or<'a>(&'a self, key: &str, default: &'a str) -> Option<&'a str> {
        match self.attrs.get(key) {
            None => Some(default),
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => None,
        }
    }
}

pub struct Request {
    pub model_schema_version: String,
    pub root_name: String,
    pub nodes: Vec<AstNode>,
    pub walk_order: Vec<usize>,
    pub lowered: HashMap<usize, Option<Expr>>,
    pub tables: Tables,
}

fn expect_str(map: &Map<String, Value>, key: &str) -> Res<String> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(Fail::Reject("invalid_request_field"))
}

fn parse_char_map(value: Option<&Value>, value_is_char: bool) -> Res<HashMap<char, String>> {
    let Some(Value::Object(map)) = value else {
        return reject("invalid_char_table");
    };
    let mut out = HashMap::with_capacity(map.len());
    for (k, v) in map {
        let mut chars = k.chars();
        let Some(ch) = chars.next() else {
            return reject("invalid_char_table");
        };
        if chars.next().is_some() {
            return reject("invalid_char_table");
        }
        let Some(s) = v.as_str() else {
            return reject("invalid_char_table");
        };
        if value_is_char && (s.chars().count() != 1 || !s.bytes().all(|b| b.is_ascii_digit())) {
            return reject("invalid_char_table");
        }
        out.insert(ch, s.to_owned());
    }
    Ok(out)
}

pub fn parse_request(root: Value, expected_protocol: &str, work: &mut Work) -> Res<Request> {
    let Value::Object(mut obj) = root else {
        return reject("request_must_be_object");
    };
    if obj.get("protocol").and_then(Value::as_str) != Some(expected_protocol) {
        return reject("protocol_mismatch");
    }
    let model_schema_version = expect_str(&obj, "model_schema_version")?;
    let root_name = expect_str(&obj, "root_name")?;

    let fold = parse_char_map(obj.get("fold"), false)?;
    let lower = parse_char_map(obj.get("lower"), false)?;
    let escapes = parse_char_map(obj.get("escapes"), false)?;
    let digits_raw = parse_char_map(obj.get("digits"), true)?;
    let mut digits = HashMap::with_capacity(digits_raw.len());
    for (k, v) in digits_raw {
        if let Some(d) = v.chars().next() {
            digits.insert(k, d);
        }
    }
    let tables = Tables {
        fold,
        lower,
        escapes,
        digits,
    };

    let Some(Value::Array(raw_nodes)) = obj.remove("nodes") else {
        return reject("missing_nodes");
    };
    if raw_nodes.is_empty() || raw_nodes.len() > MAX_AST_NODES {
        return reject("node_budget");
    }

    let nodes_len = raw_nodes.len();
    let mut nodes = Vec::with_capacity(nodes_len);
    for item in raw_nodes {
        work.tick()?;
        let Value::Object(mut node_map) = item else {
            return reject("invalid_node");
        };
        let kind = expect_str(&node_map, "k")?;
        let origin_tag = expect_str(&node_map, "t")?;
        let name = expect_str(&node_map, "n")?;
        let Some(Value::Object(attrs)) = node_map.remove("a") else {
            return reject("invalid_node_attrs");
        };
        let raw_expression = node_map.remove("re").unwrap_or(Value::Null);
        let Some(Value::Array(children_raw)) = node_map.remove("c") else {
            return reject("invalid_node_children");
        };
        let mut children = Vec::with_capacity(children_raw.len());
        for child_val in children_raw {
            let Some(idx) = child_val.as_u64() else {
                return reject("invalid_child_index");
            };
            let idx_usize =
                usize::try_from(idx).map_err(|_| Fail::Reject("invalid_child_index"))?;
            if idx_usize >= nodes_len {
                return reject("invalid_child_index");
            }
            children.push(idx_usize);
        }
        nodes.push(AstNode {
            kind,
            origin_tag,
            name,
            attrs,
            raw_expression,
            children,
        });
    }

    for node in &nodes {
        for &child in &node.children {
            if child >= nodes.len() {
                return reject("invalid_child_index");
            }
        }
    }

    let mut walk_order = Vec::with_capacity(nodes.len());
    let mut visited = vec![false; nodes.len()];
    let mut stack: Vec<(usize, usize)> = vec![(0, 1)];
    while let Some((idx, depth)) = stack.pop() {
        work.tick()?;
        if depth > MAX_AST_DEPTH {
            return reject("ast_depth_limit");
        }
        if visited[idx] {
            return reject("ast_cycle");
        }
        visited[idx] = true;
        walk_order.push(idx);
        for &child in nodes[idx].children.iter().rev() {
            stack.push((child, depth + 1));
        }
    }

    let Some(Value::Object(lowered_map)) = obj.remove("lowered") else {
        return reject("missing_lowered");
    };
    let mut lowered = HashMap::with_capacity(lowered_map.len());
    let mut total_visits = 0usize;
    for (key, val) in lowered_map {
        work.tick()?;
        let idx = key
            .parse::<usize>()
            .map_err(|_| Fail::Reject("invalid_lowered_key"))?;
        if idx >= nodes.len() {
            return reject("invalid_lowered_key");
        }
        if val.is_null() {
            lowered.insert(idx, None);
        } else {
            let expr = json_to_expr(&val, work)?;
            let visits = crate::dax::validate_expression(&expr)?;
            total_visits = total_visits.saturating_add(visits);
            if total_visits > MAX_MODEL_VISITS {
                return Err(crate::py::dax_error("model_limit"));
            }
            lowered.insert(idx, Some(expr));
        }
    }

    Ok(Request {
        model_schema_version,
        root_name,
        nodes,
        walk_order,
        lowered,
        tables,
    })
}
