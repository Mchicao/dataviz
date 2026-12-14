mod planner;
mod printable;

use std::collections::HashSet;

use planner::{
    CalculatedRequest, Entity, Node, PlanOutcome, PlanRequest, Policy, RAW_ATTRS, SelectItem,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.service_query_planner.v1";
pub const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 16;
pub const MAX_JSON_NODES: usize = 8_000_000;
pub const MAX_EXPRESSION_NODES: usize = 1_000_000;

type Rejection = &'static str;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), Rejection> {
    if obj.len() != allowed.len() || !allowed.iter().all(|key| obj.contains_key(*key)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn field<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a Value, Rejection> {
    obj.get(key).ok_or("missing_field")
}

fn string(value: &Value) -> Result<String, Rejection> {
    value.as_str().map(str::to_owned).ok_or("bad_string_field")
}

fn boolean(value: &Value) -> Result<bool, Rejection> {
    value.as_bool().ok_or("bad_bool_field")
}

fn array(value: &Value) -> Result<&Vec<Value>, Rejection> {
    value.as_array().ok_or("bad_array_field")
}

fn optional_u64(value: &Value) -> Result<Option<u64>, Rejection> {
    match value {
        Value::Null => Ok(None),
        Value::Number(number) => number.as_u64().map(Some).ok_or("bad_integer_field"),
        _ => Err("bad_integer_field"),
    }
}

fn index(value: &Value, bound: usize) -> Result<usize, Rejection> {
    let raw = value.as_u64().ok_or("bad_node_index")?;
    usize::try_from(raw)
        .ok()
        .filter(|candidate| *candidate < bound)
        .ok_or("bad_node_index")
}

fn indices(value: &Value, bound: usize) -> Result<Vec<usize>, Rejection> {
    array(value)?
        .iter()
        .map(|item| index(item, bound))
        .collect()
}

fn string_set(value: &Value) -> Result<HashSet<String>, Rejection> {
    let mut set = HashSet::new();
    for item in array(value)? {
        if !set.insert(string(item)?) {
            return Err("duplicate_set_member");
        }
    }
    Ok(set)
}

fn nodes(value: &Value) -> Result<Vec<Node>, Rejection> {
    let items = array(value)?;
    if items.len() > MAX_EXPRESSION_NODES {
        return Err("expression_node_budget");
    }
    let mut out = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let [kind, name, entity, children] = array(item)?.as_slice() else {
            return Err("bad_node_shape");
        };
        out.push(Node {
            kind: string(kind)?,
            name: string(name)?,
            entity: string(entity)?,
            children: indices(children, position)?,
        });
    }
    Ok(out)
}

fn select(value: &Value, bound: usize) -> Result<Vec<SelectItem>, Rejection> {
    array(value)?
        .iter()
        .map(|item| match array(item)?.as_slice() {
            [alias, expression] => Ok(SelectItem {
                alias: string(alias)?,
                expression: index(expression, bound)?,
            }),
            _ => Err("bad_select_shape"),
        })
        .collect()
}

fn entities(value: &Value) -> Result<Vec<Entity>, Rejection> {
    array(value)?
        .iter()
        .map(|item| {
            let [name, fields] = array(item)?.as_slice() else {
                return Err("bad_entity_shape");
            };
            let fields = array(fields)?
                .iter()
                .map(|entry| match array(entry)?.as_slice() {
                    [field_name, has_expression] => {
                        Ok((string(field_name)?, boolean(has_expression)?))
                    }
                    _ => Err("bad_field_shape"),
                })
                .collect::<Result<Vec<_>, Rejection>>()?;
            Ok(Entity {
                name: string(name)?,
                fields,
            })
        })
        .collect()
}

fn metrics(value: &Value, bound: usize) -> Result<Vec<(String, usize)>, Rejection> {
    array(value)?
        .iter()
        .map(|item| match array(item)?.as_slice() {
            [name, expression] => Ok((string(name)?, index(expression, bound)?)),
            _ => Err("bad_metric_shape"),
        })
        .collect()
}

fn raw_attributes(value: &Value) -> Result<Vec<Vec<String>>, Rejection> {
    array(value)?
        .iter()
        .map(|item| {
            let mut seen = HashSet::new();
            array(item)?
                .iter()
                .map(|attr| {
                    let attr = string(attr)?;
                    if !RAW_ATTRS.contains(&attr.as_str()) || !seen.insert(attr.clone()) {
                        return Err("bad_raw_attribute");
                    }
                    Ok(attr)
                })
                .collect()
        })
        .collect()
}

fn policy(value: &Value) -> Result<Policy, Rejection> {
    let obj = value.as_object().ok_or("bad_policy")?;
    require_keys(
        obj,
        &[
            "allowed_datasources",
            "allowed_fields",
            "denied_fields",
            "max_limit",
            "default_limit",
            "require_non_empty_select",
            "reject_raw_expressions",
        ],
    )?;
    Ok(Policy {
        allowed_datasources: string_set(field(obj, "allowed_datasources")?)?,
        allowed_fields: string_set(field(obj, "allowed_fields")?)?,
        denied_fields: string_set(field(obj, "denied_fields")?)?,
        max_limit: optional_u64(field(obj, "max_limit")?)?,
        default_limit: optional_u64(field(obj, "default_limit")?)?,
        require_non_empty_select: boolean(field(obj, "require_non_empty_select")?)?,
        reject_raw_expressions: boolean(field(obj, "reject_raw_expressions")?)?,
    })
}

fn has_calculated(obj: &Map<String, Value>) -> Result<Value, Rejection> {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "nodes",
            "model_present",
            "entities",
            "metrics",
            "select",
            "filters",
            "selections",
            "group_by",
            "sort_by",
            "dataset_name",
        ],
    )?;
    let nodes = nodes(field(obj, "nodes")?)?;
    let bound = nodes.len();
    let request = CalculatedRequest {
        model_present: boolean(field(obj, "model_present")?)?,
        entities: entities(field(obj, "entities")?)?,
        metrics: metrics(field(obj, "metrics")?, bound)?,
        select: select(field(obj, "select")?, bound)?,
        filters: indices(field(obj, "filters")?, bound)?,
        selections: indices(field(obj, "selections")?, bound)?,
        group_by: indices(field(obj, "group_by")?, bound)?,
        sort_by: indices(field(obj, "sort_by")?, bound)?,
        dataset_name: string(field(obj, "dataset_name")?)?,
        nodes,
    };
    let calculated = planner::has_calculated_query_fields(&request);
    Ok(envelope(
        "ok",
        json!({"result": {"calculated": calculated}}),
    ))
}

fn plan(obj: &Map<String, Value>) -> Result<Value, Rejection> {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "nodes",
            "raw_attributes",
            "policy",
            "from_datasource",
            "select",
            "filters",
            "selections",
            "group_by",
            "limit",
        ],
    )?;
    let nodes = nodes(field(obj, "nodes")?)?;
    let bound = nodes.len();
    let request = PlanRequest {
        raw_attributes: raw_attributes(field(obj, "raw_attributes")?)?,
        policy: policy(field(obj, "policy")?)?,
        from_datasource: string(field(obj, "from_datasource")?)?,
        select: select(field(obj, "select")?, bound)?,
        filters: indices(field(obj, "filters")?, bound)?,
        selections: indices(field(obj, "selections")?, bound)?,
        group_by: indices(field(obj, "group_by")?, bound)?,
        limit: optional_u64(field(obj, "limit")?)?,
        nodes,
    };
    Ok(match planner::plan(&request)? {
        PlanOutcome::Planned { limit, applied } => envelope(
            "ok",
            json!({"result": {"limit": limit, "applied": applied}}),
        ),
        PlanOutcome::Violation(message) => {
            envelope("policy_violation", json!({"message": message}))
        }
    })
}

fn execute(input: &[u8], max_request_bytes: usize) -> Result<Value, Rejection> {
    if input.len() > max_request_bytes {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: max_request_bytes,
        max_number_len: 4400,
    };
    let value = dataviz_json::parse(input, &limits)?;
    let obj = value.as_object().ok_or("bad_request")?;
    if obj.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    match obj.get("op").and_then(Value::as_str) {
        Some("has_calculated_query_fields") => has_calculated(obj),
        Some("plan") => plan(obj),
        Some(_) => Err("unknown_op"),
        None => Err("missing_op"),
    }
}

pub fn run_with_budgets(
    input: &[u8],
    max_request_bytes: usize,
    max_response_bytes: usize,
) -> Vec<u8> {
    let response = match execute(input, max_request_bytes) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({"reason": reason})),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, max_response_bytes)
}

pub fn run(input: &[u8]) -> Vec<u8> {
    run_with_budgets(input, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES)
}
