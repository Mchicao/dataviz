pub mod powerbi;
pub mod predicate;
pub mod tableau;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Value, json};

use crate::errors::source_security_policy_unsupported;
use crate::ir_compiler::items;
use crate::powerbi_runtime::data_unavailable;
use predicate::{Predicate, Translation, Unsupported, roles_in, to_expression};

const MAX_POLICIES: usize = 512;
const MAX_ROLE_CHARS: usize = 200;
const MAX_DESCRIPTION_CHARS: usize = 1_000;
const MAX_LISTED: usize = 20;

#[derive(Debug, Clone)]
pub struct Policy {
    pub name: String,
    pub entity: String,
    pub source: String,
    pub predicate: Translation<Predicate>,
}

#[derive(Debug, Default)]
pub struct SecurityPlan {
    pub policies: Vec<Policy>,
    pub ignored: Vec<String>,
    pub review: Vec<(String, Unsupported)>,
    pub hidden_fields: BTreeMap<String, Vec<Value>>,
    pub secured_filters: BTreeSet<(String, String)>,
    pub conflicts: Vec<(String, String)>,
}

impl SecurityPlan {
    pub fn is_empty(&self) -> bool {
        self.policies.is_empty() && self.ignored.is_empty() && self.review.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct SecurityOutcome {
    pub policies: usize,
    pub roles: BTreeSet<String>,
    pub diagnostics: Vec<Value>,
}

impl SecurityOutcome {
    pub fn is_active(&self) -> bool {
        self.policies > 0
    }

    pub fn summary(&self) -> Value {
        json!({
            "policies": self.policies,
            "roles": self.roles,
            "requires_review": self
                .diagnostics
                .iter()
                .filter(|entry| entry["code"] == "SECURITY_POLICY_REQUIRES_REVIEW")
                .count(),
        })
    }
}

fn clipped(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn valid_role(name: &str) -> bool {
    !name.trim().is_empty()
        && name.trim() == name
        && name.chars().count() <= MAX_ROLE_CHARS
        && !name.chars().any(char::is_control)
}

fn diagnostic(code: &str, message: String) -> Value {
    json!({"code": code, "severity": "warning", "message": message})
}

fn needs_review(name: &str, reason: &Unsupported) -> Value {
    diagnostic(
        "SECURITY_POLICY_REQUIRES_REVIEW",
        format!(
            "\"{name}\" could not be translated ({}). The data it protects stays hidden until the policy is defined in DataVIZ.",
            reason.0
        ),
    )
}

pub fn withhold_results(runtime_results: &mut Value) -> ServiceResult<()> {
    let results = runtime_results
        .as_object_mut()
        .ok_or_else(|| ServiceError::internal("runtime results must be an object"))?;
    results.insert("forecast_models".into(), json!({}));
    if let Some(visuals) = results.get_mut("visuals").and_then(Value::as_object_mut) {
        for state in visuals.values_mut() {
            if state["status"] != "data_unavailable" {
                *state = data_unavailable("requires_viewer_identity");
            }
        }
    }
    Ok(())
}

pub fn report(runtime_results: &mut Value, diagnostics: &[Value]) -> ServiceResult<()> {
    let results = runtime_results
        .as_object_mut()
        .ok_or_else(|| ServiceError::internal("runtime results must be an object"))?;
    if !diagnostics.is_empty()
        && let Some(entries) = results
            .entry("diagnostics")
            .or_insert_with(|| json!([]))
            .as_array_mut()
    {
        entries.extend(diagnostics.iter().cloned());
    }
    Ok(())
}

type PhysicalColumns = BTreeMap<(String, String), Option<String>>;

fn fields_in(predicate: &Predicate, found: &mut BTreeSet<(String, String)>) {
    match predicate {
        Predicate::Field { entity, name, .. } => {
            found.insert((entity.clone(), name.clone()));
        }
        Predicate::Not(item) => fields_in(item, found),
        Predicate::Binary(_, left, right) => {
            fields_in(left, found);
            fields_in(right, found);
        }
        Predicate::Call(_, items) => items.iter().for_each(|item| fields_in(item, found)),
        Predicate::When(branches, fallback) => {
            for (condition, value) in branches {
                fields_in(condition, found);
                fields_in(value, found);
            }
            fields_in(fallback, found);
        }
        _ => {}
    }
}

fn source_column(field: &Value) -> &str {
    field["source_column"]
        .as_str()
        .filter(|column| !column.is_empty())
        .or_else(|| field["name"].as_str())
        .unwrap_or_default()
}

fn bind_physical_columns(entities: &mut [Value], policies: &[Policy]) -> PhysicalColumns {
    let mut used = BTreeSet::new();
    for policy in policies {
        if let Ok(predicate) = &policy.predicate {
            fields_in(predicate, &mut used);
        }
    }
    let mut columns = PhysicalColumns::new();
    for (owner, name) in used {
        let Some(fields) = entities
            .iter_mut()
            .find(|entity| entity["name"] == owner.as_str())
            .and_then(|entity| entity["fields"].as_array_mut())
        else {
            continue;
        };
        let Some(field) = fields.iter().find(|field| field["name"] == name.as_str()) else {
            continue;
        };
        let physical = source_column(field).to_owned();
        let existing = fields
            .iter()
            .find(|field| field["name"] == physical.as_str());
        let usable = match existing {
            Some(field) => field["expression"].is_null() && source_column(field) == physical,
            None => {
                let mut hidden = field.clone();
                hidden["name"] = json!(physical);
                hidden["hidden"] = json!(true);
                hidden["is_key"] = json!(false);
                fields.push(hidden);
                true
            }
        };
        columns.insert((owner, name), usable.then_some(physical));
    }
    columns
}

fn use_physical_columns(expression: &mut Value, columns: &PhysicalColumns) -> Translation<()> {
    if expression["kind"] == "field_ref" {
        let key = (
            expression["entity"].as_str().unwrap_or_default().to_owned(),
            expression["name"].as_str().unwrap_or_default().to_owned(),
        );
        match columns.get(&key) {
            Some(Some(column)) => expression["name"] = json!(column),
            _ => return predicate::unsupported("a policy column has no safe physical source"),
        }
    }
    if let Some(children) = expression["children"].as_array_mut() {
        for child in children {
            use_physical_columns(child, columns)?;
        }
    }
    Ok(())
}

pub fn apply(plan: SecurityPlan, semantic_model: &mut Value) -> ServiceResult<SecurityOutcome> {
    let mut outcome = SecurityOutcome::default();
    for name in plan.ignored {
        outcome.diagnostics.push(diagnostic(
            "SECURITY_POLICY_NOT_APPLIED",
            format!(
                "\"{name}\" is defined in the source but no filter uses it, so it was not migrated."
            ),
        ));
    }
    for (name, reason) in &plan.review {
        outcome.diagnostics.push(needs_review(name, reason));
    }
    if !plan.conflicts.is_empty() {
        let pairs = plan
            .conflicts
            .iter()
            .take(MAX_LISTED)
            .map(|(left, right)| format!("{left} + {right}"))
            .collect::<Vec<_>>()
            .join(", ");
        outcome.diagnostics.push(diagnostic(
            "SECURITY_ROLES_CANNOT_COMBINE",
            format!(
                "These roles filter different tables, so a person with both sees no data. Give each person only one of them: {pairs}."
            ),
        ));
    }
    if plan.policies.is_empty() {
        return Ok(outcome);
    }
    if plan.policies.len() > MAX_POLICIES {
        return Err(source_security_policy_unsupported());
    }
    let entities = semantic_model["entities"]
        .as_array_mut()
        .ok_or_else(|| ServiceError::internal("semantic model must list its entities"))?;
    for (owner, fields) in plan.hidden_fields {
        let target = entities
            .iter_mut()
            .find(|entity| entity["name"] == owner.as_str())
            .and_then(|entity| entity["fields"].as_array_mut());
        if let Some(target) = target {
            target.extend(fields);
        }
    }
    let physical = bind_physical_columns(entities, &plan.policies);
    let known: BTreeSet<String> = entities
        .iter()
        .filter_map(|entity| entity["name"].as_str().map(str::to_owned))
        .collect();
    let mut names: BTreeSet<String> = items(semantic_model, "rls_intents")
        .iter()
        .filter_map(|intent| intent["name"].as_str().map(str::to_owned))
        .collect();
    let mut intents = items(semantic_model, "rls_intents").to_vec();
    for policy in plan.policies {
        if !known.contains(&policy.entity) {
            return Err(source_security_policy_unsupported());
        }
        let translated = policy.predicate.and_then(|predicate| {
            let mut roles = BTreeSet::new();
            roles_in(&predicate, &mut roles);
            if roles.iter().any(|role| !valid_role(role)) {
                return predicate::unsupported("a role or user name is not valid");
            }
            let mut expression = to_expression(&predicate)?;
            use_physical_columns(&mut expression, &physical)?;
            Ok((expression, roles))
        });
        let expression = match translated {
            Ok((expression, roles)) => {
                outcome.roles.extend(roles);
                expression
            }
            Err(reason) => {
                outcome
                    .diagnostics
                    .push(needs_review(&policy.name, &reason));
                to_expression(&Predicate::Bool(false))
                    .map_err(|reason| ServiceError::internal(reason.0))?
            }
        };
        let base = clipped(policy.name.trim(), MAX_ROLE_CHARS);
        let mut name = base.clone();
        let mut suffix = 2;
        while !names.insert(name.clone()) {
            name = format!("{base} ({suffix})");
            suffix += 1;
        }
        intents.push(json!({
            "name": name,
            "entity": policy.entity,
            "expression": expression,
            "roles": [],
            "description": clipped(&policy.source, MAX_DESCRIPTION_CHARS),
        }));
        outcome.policies += 1;
    }
    semantic_model["rls_intents"] = intents.into();
    if !outcome.roles.is_empty() {
        outcome.diagnostics.push(diagnostic(
            "SECURITY_ROLES_REQUIRE_MEMBERS",
            format!(
                "Assign members to the migrated roles before sharing: {}.",
                outcome
                    .roles
                    .iter()
                    .take(MAX_LISTED)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    Ok(outcome)
}
