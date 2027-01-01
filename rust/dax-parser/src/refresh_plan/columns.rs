use super::Step;
use super::fields::{CONFLICT, Field, Planned, formulas, select};
use super::text::{call, fold};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

const EVENT_FUNCTIONS: &str = "PATH|PATHITEM|PATHLENGTH|RANKX|LOOKUPVALUE";

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub table: String,
    pub fields: Value,
    pub today: Option<String>,
    pub columns: Vec<String>,
}

pub fn plan(request: &Request) -> Planned<Option<Step>> {
    append(
        &request.table,
        &request.fields,
        request.today.as_deref(),
        request.columns.iter().map(String::as_str),
    )
}

pub fn append<'a>(
    table: &str,
    fields: &Value,
    today: Option<&str>,
    existing: impl Iterator<Item = &'a str>,
) -> Planned<Option<Step>> {
    let fields = select(fields, "calculated")?;
    if fields.is_empty() {
        return Ok(None);
    }
    let bindings = fields
        .iter()
        .map(Field::binding)
        .collect::<Planned<Vec<_>>>()?;
    let existing: HashSet<String> = existing.map(fold).collect();
    if fields
        .iter()
        .any(|field| existing.contains(&fold(field.name)))
    {
        return Err(CONFLICT);
    }
    let formulas = formulas(&fields)?;
    let worker = column_worker(formulas.iter().map(|formula| formula.expression));
    Ok(Some(Step {
        worker,
        request: json!({"table": table, "today": today, "calculated": formulas}),
        bindings,
        source: None,
        next: None,
    }))
}

pub fn column_worker<'a>(mut expressions: impl Iterator<Item = &'a str>) -> &'static str {
    let events = call(EVENT_FUNCTIONS);
    if expressions.any(|expression| events.is_match(expression)) {
        "event_columns"
    } else {
        "calculated_columns"
    }
}
