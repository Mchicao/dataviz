use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::printable::NON_PRINTABLE;

pub const RAW_ATTRS: [&str; 4] = ["raw_sql", "raw_expr", "raw_expression", "python_code"];
pub const MAX_CALCULATED_VISITS: usize = 4096;
pub const MAX_FIELD_WALK: usize = 1_000_000;

pub struct Node {
    pub kind: String,
    pub name: String,
    pub entity: String,
    pub children: Vec<usize>,
}

pub struct SelectItem {
    pub alias: String,
    pub expression: usize,
}

pub struct Entity {
    pub name: String,
    pub fields: Vec<(String, bool)>,
}

pub struct CalculatedRequest {
    pub nodes: Vec<Node>,
    pub model_present: bool,
    pub entities: Vec<Entity>,
    pub metrics: Vec<(String, usize)>,
    pub select: Vec<SelectItem>,
    pub filters: Vec<usize>,
    pub selections: Vec<usize>,
    pub group_by: Vec<usize>,
    pub sort_by: Vec<usize>,
    pub dataset_name: String,
}

pub struct Policy {
    pub allowed_datasources: HashSet<String>,
    pub allowed_fields: HashSet<String>,
    pub denied_fields: HashSet<String>,
    pub max_limit: Option<u64>,
    pub default_limit: Option<u64>,
    pub require_non_empty_select: bool,
    pub reject_raw_expressions: bool,
}

pub struct PlanRequest {
    pub nodes: Vec<Node>,
    pub raw_attributes: Vec<Vec<String>>,
    pub policy: Policy,
    pub from_datasource: String,
    pub select: Vec<SelectItem>,
    pub filters: Vec<usize>,
    pub selections: Vec<usize>,
    pub group_by: Vec<usize>,
    pub limit: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub enum PlanOutcome {
    Planned {
        limit: Option<u64>,
        applied: Vec<String>,
    },
    Violation(String),
}

fn is_printable(ch: char) -> bool {
    let code = ch as u32;
    NON_PRINTABLE
        .binary_search_by(|&(start, end)| {
            if end < code {
                std::cmp::Ordering::Less
            } else if start > code {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_err()
}

pub fn python_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for ch in text.chars() {
        let code = ch as u32;
        if ch == quote || ch == '\\' {
            out.push('\\');
            out.push(ch);
        } else if ch == '\t' {
            out.push_str("\\t");
        } else if ch == '\n' {
            out.push_str("\\n");
        } else if ch == '\r' {
            out.push_str("\\r");
        } else if code < 0x20 || code == 0x7f {
            let _ = write!(out, "\\x{code:02x}");
        } else if code < 0x7f || is_printable(ch) {
            out.push(ch);
        } else if code <= 0xff {
            let _ = write!(out, "\\x{code:02x}");
        } else if code <= 0xffff {
            let _ = write!(out, "\\u{code:04x}");
        } else {
            let _ = write!(out, "\\U{code:08x}");
        }
    }
    out.push(quote);
    out
}

fn python_list_repr(items: &[&str]) -> String {
    let parts: Vec<String> = items.iter().map(|item| python_repr(item)).collect();
    format!("[{}]", parts.join(", "))
}

pub fn has_calculated_query_fields(request: &CalculatedRequest) -> bool {
    if !request.model_present {
        return false;
    }
    let calculated: HashSet<(&str, &str)> = request
        .entities
        .iter()
        .flat_map(|entity| {
            entity
                .fields
                .iter()
                .filter(|(_, has_expression)| *has_expression)
                .map(|(field, _)| (entity.name.as_str(), field.as_str()))
        })
        .collect();
    if calculated.is_empty() {
        return false;
    }
    let metrics: HashMap<&str, usize> = request
        .metrics
        .iter()
        .map(|(name, expression)| (name.as_str(), *expression))
        .collect();
    let nodes = &request.nodes;
    let mut pending: Vec<usize> = request.select.iter().map(|item| item.expression).collect();
    pending.extend(&request.filters);
    pending.extend(&request.selections);
    pending.extend(&request.group_by);
    let aliases: HashSet<&str> = request
        .select
        .iter()
        .filter(|item| !item.alias.is_empty())
        .map(|item| item.alias.as_str())
        .collect();
    pending.extend(request.sort_by.iter().copied().filter(|&index| {
        let node = &nodes[index];
        !(node.kind == "field_ref"
            && node.entity.is_empty()
            && aliases.contains(node.name.as_str()))
    }));
    let mut seen: HashSet<&str> = HashSet::new();
    let mut visits = 0usize;
    while let Some(index) = pending.pop() {
        let node = &nodes[index];
        visits += 1;
        if visits > MAX_CALCULATED_VISITS {
            return true;
        }
        if node.kind == "field_ref" {
            let entity = if node.entity.is_empty() {
                request.dataset_name.as_str()
            } else {
                node.entity.as_str()
            };
            if calculated.contains(&(entity, node.name.as_str())) {
                return true;
            }
        }
        if node.kind == "measure_ref"
            && !seen.contains(node.name.as_str())
            && let Some(&metric) = metrics.get(node.name.as_str())
        {
            seen.insert(node.name.as_str());
            pending.push(metric);
        }
        pending.extend(&node.children);
    }
    false
}

fn referenced_fields(request: &PlanRequest) -> Result<Vec<&str>, &'static str> {
    let mut roots: Vec<usize> = request.select.iter().map(|item| item.expression).collect();
    roots.extend(&request.filters);
    roots.extend(&request.selections);
    roots.extend(&request.group_by);
    let mut referenced = Vec::new();
    let mut visits = 0usize;
    for root in roots {
        let mut stack = vec![root];
        while let Some(index) = stack.pop() {
            visits += 1;
            if visits > MAX_FIELD_WALK {
                return Err("field_walk_budget");
            }
            let node = &request.nodes[index];
            if node.kind == "field_ref" {
                referenced.push(node.name.as_str());
            }
            stack.extend(node.children.iter().rev());
        }
    }
    Ok(referenced)
}

fn reject_raw_expressions(request: &PlanRequest) -> Option<String> {
    if !request.policy.reject_raw_expressions {
        return None;
    }
    for attributes in &request.raw_attributes {
        let leaked: Vec<&str> = RAW_ATTRS
            .iter()
            .copied()
            .filter(|attr| attributes.iter().any(|present| present == attr))
            .collect();
        if !leaked.is_empty() {
            return Some(format!(
                "raw expression attribute(s) {} are forbidden in the query AST",
                python_list_repr(&leaked)
            ));
        }
    }
    None
}

fn check_datasource(request: &PlanRequest) -> Option<String> {
    let allowed = &request.policy.allowed_datasources;
    if !allowed.is_empty() && !allowed.contains(&request.from_datasource) {
        return Some(format!(
            "datasource {} not in policy allowlist ({} allowed)",
            python_repr(&request.from_datasource),
            allowed.len()
        ));
    }
    None
}

fn check_fields(request: &PlanRequest) -> Result<Option<String>, &'static str> {
    let policy = &request.policy;
    if policy.allowed_fields.is_empty() && policy.denied_fields.is_empty() {
        return Ok(None);
    }
    for name in referenced_fields(request)? {
        if policy.denied_fields.contains(name) {
            return Ok(Some(format!(
                "field {} is denied by policy",
                python_repr(name)
            )));
        }
        if !policy.allowed_fields.is_empty() && !policy.allowed_fields.contains(name) {
            return Ok(Some(format!(
                "field {} not in field allowlist",
                python_repr(name)
            )));
        }
    }
    Ok(None)
}

fn enforce_limit(limit: Option<u64>, policy: &Policy) -> (Option<u64>, Option<String>) {
    match (limit, policy.default_limit, policy.max_limit) {
        (None, Some(default), _) => (
            Some(default),
            Some(format!("default_limit applied: {default}")),
        ),
        (None, None, _) => (None, None),
        (Some(value), _, Some(max)) if value > max => {
            (Some(max), Some(format!("limit clamped: {value} -> {max}")))
        }
        (Some(value), _, _) => (Some(value), None),
    }
}

const FIELD_POLICY_REQUIRES_SELECT: &str =
    "field policy requires an explicit select list (SELECT * is not allowed)";

pub fn plan(request: &PlanRequest) -> Result<PlanOutcome, &'static str> {
    if let Some(message) = reject_raw_expressions(request) {
        return Ok(PlanOutcome::Violation(message));
    }
    if let Some(message) = check_datasource(request) {
        return Ok(PlanOutcome::Violation(message));
    }
    if let Some(message) = check_fields(request)? {
        return Ok(PlanOutcome::Violation(message));
    }
    if request.policy.require_non_empty_select && request.select.is_empty() {
        return Ok(PlanOutcome::Violation(
            "policy requires an explicit select list (SELECT * is not allowed)".to_owned(),
        ));
    }
    if request.select.is_empty()
        && !(request.policy.allowed_fields.is_empty() && request.policy.denied_fields.is_empty())
    {
        return Ok(PlanOutcome::Violation(
            FIELD_POLICY_REQUIRES_SELECT.to_owned(),
        ));
    }
    let (limit, note) = enforce_limit(request.limit, &request.policy);
    Ok(PlanOutcome::Planned {
        limit,
        applied: note.into_iter().collect(),
    })
}
