use crate::model::{SemanticModel, Target, opaque_dax_body, parse_semantic_item, walk};
use crate::value::{
    Budget, EngineError, Equality, Keyed, Work, check_keys, py_str, text, values_equal,
};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Add,
    Update,
    Remove,
}

impl OpKind {
    pub fn label(self) -> &'static str {
        match self {
            OpKind::Add => "add",
            OpKind::Update => "update",
            OpKind::Remove => "remove",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Operation {
    pub kind: OpKind,
    pub target: Target,
    pub name: String,
    pub payload: Option<Value>,
}

const OPERATION_KEYS: &[&str] = &["kind", "target", "name", "payload"];
const OP_KIND_ALLOWLIST: &str = "['add', 'remove', 'update']";
const TARGET_ALLOWLIST: &str =
    "['entity', 'filter', 'metric', 'parameter', 'relationship', 'rls_intent']";

impl Operation {
    pub fn parse(raw: &Value) -> Result<Operation, String> {
        let object = raw
            .as_object()
            .ok_or("authoring operation must be an object")?;
        check_keys(object, OPERATION_KEYS, "semantic operation")?;
        let (Some(Value::String(kind)), Some(Value::String(target)), Some(Value::String(name))) =
            (object.get("kind"), object.get("target"), object.get("name"))
        else {
            return Err("semantic operation kind, target and name must be strings".to_owned());
        };
        let raw_payload = object.get("payload").unwrap_or(&Value::Null);
        let payload = if kind == "remove" {
            if !raw_payload.is_null() {
                return Err("remove ops must not carry a payload".to_owned());
            }
            None
        } else {
            if !raw_payload.is_object() {
                let label = if kind.is_empty() {
                    "authoring"
                } else {
                    kind.as_str()
                };
                return Err(format!("{label} ops require an object payload"));
            }
            Some(parse_semantic_item(target, raw_payload)?)
        };
        let kind = match kind.as_str() {
            "add" => OpKind::Add,
            "update" => OpKind::Update,
            "remove" => OpKind::Remove,
            other => {
                return Err(format!(
                    "op kind not allowed: {}; allowlist={OP_KIND_ALLOWLIST}",
                    py_str(other)
                ));
            }
        };
        let target = Target::parse(target).ok_or_else(|| {
            format!(
                "op target not allowed: {}; allowlist={TARGET_ALLOWLIST}",
                py_str(target)
            )
        })?;
        if name.is_empty() {
            return Err("op.name must be a non-empty string".to_owned());
        }
        if let Some(payload) = &payload {
            let payload_name = text(payload, "name");
            if payload_name != name {
                return Err(format!(
                    "payload.name {} must equal op.name {}",
                    py_str(payload_name),
                    py_str(name)
                ));
            }
        }
        Ok(Operation {
            kind,
            target,
            name: name.clone(),
            payload,
        })
    }
}

fn guard_opaque_authoring(
    operation: &Operation,
    current: Option<&Value>,
) -> Result<(), EngineError> {
    let Some(payload) = &operation.payload else {
        return Ok(());
    };
    if operation.target == Target::Entity {
        let current_fields: HashMap<&str, &Value> = current
            .and_then(|entity| entity["fields"].as_array())
            .into_iter()
            .flatten()
            .map(|field| (text(field, "name"), field))
            .collect();
        for field in payload["fields"].as_array().into_iter().flatten() {
            if let Some(proposed) = opaque_dax_body(Some(field))
                && Some(proposed)
                    != opaque_dax_body(current_fields.get(text(field, "name")).copied())
            {
                return Err(EngineError::rejected(
                    "opaque_guard",
                    "authoring cannot introduce or modify opaque DAX field bodies",
                ));
            }
        }
    }
    if operation.target != Target::Metric {
        return Ok(());
    }
    let Some(proposed) = opaque_dax_body(Some(payload)) else {
        return Ok(());
    };
    if operation.kind == OpKind::Add {
        return Err(EngineError::rejected(
            "opaque_guard",
            "authoring cannot introduce opaque DAX metrics",
        ));
    }
    if opaque_dax_body(current) != Some(proposed) {
        return Err(EngineError::rejected(
            "opaque_guard",
            "authoring cannot introduce or modify opaque DAX bodies",
        ));
    }
    Ok(())
}

pub fn materialize(
    model: &SemanticModel,
    operations: &[Operation],
    budget: &Budget,
) -> Result<SemanticModel, EngineError> {
    if operations.len() > budget.max_operations {
        return Err(EngineError::bounds(
            "operations",
            "request exceeds the operation budget",
        ));
    }
    let mut working: Vec<Keyed> = Target::ALL
        .iter()
        .map(|target| Keyed::new(model.section(*target), "name"))
        .collect();
    for operation in operations {
        let section = &mut working[operation.target.index()];
        let exists = section.get(&operation.name).is_some();
        let label = operation.target.label();
        let name = py_str(&operation.name);
        match operation.kind {
            OpKind::Add if exists => {
                return Err(EngineError::rejected(
                    "duplicate_identity",
                    format!("cannot add {label} {name}: already exists"),
                ));
            }
            OpKind::Update | OpKind::Remove if !exists => {
                return Err(EngineError::rejected(
                    "missing_identity",
                    format!(
                        "cannot {} {label} {name}: not found",
                        operation.kind.label()
                    ),
                ));
            }
            OpKind::Remove => section.remove(&operation.name),
            OpKind::Add | OpKind::Update => {
                guard_opaque_authoring(operation, section.get(&operation.name))?;
                section.set(
                    &operation.name,
                    operation.payload.clone().unwrap_or(Value::Null),
                );
            }
        }
    }
    let mut sections: [Vec<Value>; 6] = Default::default();
    for (target, section) in Target::ALL.into_iter().zip(working) {
        sections[target.index()] = section.into_items();
    }
    let result = SemanticModel {
        name: model.name.clone(),
        description: model.description.clone(),
        sections,
    };
    result
        .validate()
        .map_err(|message| EngineError::rejected("model_invariant", message))?;
    check_new_expression_cycles(model, &result, budget)?;
    Ok(result)
}

type Key = (bool, String, String);

struct Definition<'a> {
    expression: &'a Value,
    owner: &'a str,
}

fn definitions(model: &SemanticModel) -> (Vec<Key>, HashMap<Key, Definition<'_>>) {
    let mut order = Vec::new();
    let mut table = HashMap::new();
    for entity in model.section(Target::Entity) {
        let owner = text(entity, "name");
        for field in entity["fields"].as_array().into_iter().flatten() {
            let expression = &field["expression"];
            if expression.is_null() {
                continue;
            }
            let key = (false, owner.to_owned(), text(field, "name").to_owned());
            table.insert(key.clone(), Definition { expression, owner });
            order.push(key);
        }
    }
    for metric in model.section(Target::Metric) {
        let key = (true, String::new(), text(metric, "name").to_owned());
        table.insert(
            key.clone(),
            Definition {
                expression: &metric["expression"],
                owner: text(metric, "entity"),
            },
        );
        order.push(key);
    }
    (order, table)
}

fn key_repr(key: &Key) -> String {
    format!(
        "({}, {}, {})",
        py_str(if key.0 { "metric" } else { "field" }),
        py_str(&key.1),
        py_str(&key.2)
    )
}

fn check_new_expression_cycles(
    before: &SemanticModel,
    after: &SemanticModel,
    budget: &Budget,
) -> Result<(), EngineError> {
    let (_, old) = definitions(before);
    let (order, current) = definitions(after);
    let mut pending: Vec<Key> = order
        .iter()
        .filter(|key| {
            let now = &current[*key];
            old.get(*key).is_none_or(|previous| {
                previous.owner != now.owner
                    || !values_equal(previous.expression, now.expression, Equality::Strict)
            })
        })
        .cloned()
        .collect();
    if pending.is_empty() {
        return Ok(());
    }
    let mut by_name: HashMap<&str, Vec<&Key>> = HashMap::new();
    for key in &order {
        if !key.0 {
            by_name.entry(key.2.as_str()).or_default().push(key);
        }
    }
    let mut work = Work::new(budget.max_work);
    let mut graph: HashMap<Key, BTreeSet<Key>> = HashMap::new();
    let mut discovered: Vec<Key> = Vec::new();
    while let Some(key) = pending.pop() {
        if graph.contains_key(&key) {
            continue;
        }
        let definition = &current[&key];
        let mut dependencies = BTreeSet::new();
        for node in walk(definition.expression) {
            work.spend(1)?;
            let kind = text(node, "kind");
            match kind {
                "measure_ref" => {
                    dependencies.insert((true, String::new(), text(node, "name").to_owned()));
                }
                "field_ref" | "lookup_map" | "set_membership" => {
                    let name = if kind == "set_membership" {
                        text(node, "entity")
                    } else {
                        text(node, "name")
                    };
                    let node_entity = text(node, "entity");
                    let entity = if kind == "field_ref" && !node_entity.is_empty() {
                        node_entity
                    } else {
                        definition.owner
                    };
                    if entity.is_empty() {
                        let matches = by_name.get(name).map_or(&[][..], Vec::as_slice);
                        work.spend(matches.len())?;
                        dependencies.extend(matches.iter().map(|key| (*key).clone()));
                    } else {
                        dependencies.insert((false, entity.to_owned(), name.to_owned()));
                    }
                }
                _ => {}
            }
        }
        dependencies.retain(|dependency| current.contains_key(dependency));
        pending.extend(dependencies.iter().cloned());
        discovered.push(key.clone());
        graph.insert(key, dependencies);
    }
    if let Some(cycle) = find_cycle(&discovered, &graph, &mut work)? {
        let rendered: Vec<String> = cycle.iter().map(key_repr).collect();
        return Err(EngineError::rejected(
            "cycle",
            format!("Cyclic expression dependency: [{}]", rendered.join(", ")),
        ));
    }
    Ok(())
}

fn find_cycle(
    nodes: &[Key],
    graph: &HashMap<Key, BTreeSet<Key>>,
    work: &mut Work,
) -> Result<Option<Vec<Key>>, EngineError> {
    let mut state: HashMap<&Key, u8> = HashMap::with_capacity(nodes.len());
    for root in nodes {
        if state.contains_key(root) {
            continue;
        }
        let mut path: Vec<&Key> = vec![root];
        let mut iterators = vec![graph[root].iter()];
        state.insert(root, 1);
        while let Some(iterator) = iterators.last_mut() {
            work.spend(1)?;
            match iterator.next() {
                Some(next) => match state.get(next).copied() {
                    Some(1) => {
                        let start = path.iter().position(|key| *key == next).unwrap_or(0);
                        let mut cycle: Vec<Key> =
                            path[start..].iter().map(|key| (*key).clone()).collect();
                        cycle.push(next.clone());
                        return Ok(Some(cycle));
                    }
                    Some(_) => {}
                    None => {
                        state.insert(next, 1);
                        path.push(next);
                        iterators.push(graph[next].iter());
                    }
                },
                None => {
                    if let Some(done) = path.pop() {
                        state.insert(done, 2);
                    }
                    iterators.pop();
                }
            }
        }
    }
    Ok(None)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Removed,
    Changed,
}

impl ChangeKind {
    pub fn label(self) -> &'static str {
        match self {
            ChangeKind::Added => "added",
            ChangeKind::Removed => "removed",
            ChangeKind::Changed => "changed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub target: Target,
    pub name: String,
    pub kind: ChangeKind,
}

fn index_section(model: &SemanticModel, target: Target) -> HashMap<&str, &Value> {
    model
        .section(target)
        .iter()
        .map(|item| (text(item, "name"), item))
        .collect()
}

pub fn diff(before: &SemanticModel, after: &SemanticModel) -> Vec<Change> {
    let mut changes = Vec::new();
    for target in Target::ALL {
        let (old, new) = (index_section(before, target), index_section(after, target));
        let change = |name: &str, kind| Change {
            target,
            name: name.to_owned(),
            kind,
        };
        for item in after.section(target) {
            let name = text(item, "name");
            if !old.contains_key(name) {
                changes.push(change(name, ChangeKind::Added));
            }
        }
        for item in before.section(target) {
            let name = text(item, "name");
            if !new.contains_key(name) {
                changes.push(change(name, ChangeKind::Removed));
            }
        }
        for item in before.section(target) {
            let name = text(item, "name");
            if new
                .get(name)
                .is_some_and(|other| !values_equal(item, other, Equality::Strict))
            {
                changes.push(change(name, ChangeKind::Changed));
            }
        }
    }
    changes
}
