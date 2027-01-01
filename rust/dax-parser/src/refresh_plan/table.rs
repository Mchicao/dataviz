use super::columns;
use super::fields::{Binding, CONFLICT, Planned, formulas, select};
use super::text::{BOUNDARY, SPACE, WORD, call, is_space, pattern};
use super::{Outcome, Step};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

const UNDECLARED: &str = "source_columns_undeclared";
const UNSUPPORTED: &str = "calculation_unsupported";
const DEPENDENCY_MISSING: &str = "calculation_dependency_missing";
const RELATIONSHIP_UNSUPPORTED: &str = "calculation_relationship_unsupported";

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub table: String,
    pub expression: String,
    pub fields: Value,
    pub today: Option<String>,
    pub datasets: HashSet<String>,
    pub relationships: Vec<Value>,
    pub remaining_rows: u64,
    pub remaining_cells: u64,
}

fn declared(request: &Request) -> Planned<Vec<Binding>> {
    let mut keys = HashSet::new();
    let mut bindings = Vec::new();
    for field in select(&request.fields, "calculatedTableColumn")? {
        let key = field.source_column()?;
        if key.is_empty() || !keys.insert(key.clone()) {
            return Err(CONFLICT);
        }
        bindings.push(Binding {
            key,
            name: field.name.to_owned(),
            kind: field.kind()?,
        });
    }
    if bindings.is_empty() {
        return Err(UNDECLARED);
    }
    Ok(bindings)
}

fn constructed(expression: &str) -> bool {
    expression.trim_start_matches(is_space).starts_with('{')
        || pattern(&format!(r"^{SPACE}*(?i:GENERATESERIES){SPACE}*\(")).is_match(expression)
}

pub fn partition_dependency(expression: &str) -> Option<String> {
    if constructed(expression) {
        return None;
    }
    dependency(expression).ok()
}

fn dependency(expression: &str) -> Planned<String> {
    let reference = pattern(&format!(
        r"{BOUNDARY}(?i:MIN|VALUES|FILTER){SPACE}*\({SPACE}*(?:'((?:[^']|'')+)'|({WORD}+)){SPACE}*[\[,)]"
    ));
    let captures = reference.captures(expression).ok_or(UNSUPPORTED)?;
    captures
        .get(1)
        .or_else(|| captures.get(2))
        .map(|name| name.as_str().replace("''", "'"))
        .ok_or(UNSUPPORTED)
}

fn single_column(columns: &Value) -> Planned<&str> {
    match columns.as_array().map(Vec::as_slice) {
        Some([Value::String(column)]) => Ok(column),
        _ => Err(RELATIONSHIP_UNSUPPORTED),
    }
}

fn relationship<'a>(request: &'a Request, source: &str) -> Planned<[&'a str; 2]> {
    let mut links = request.relationships.iter().filter(|link| {
        link["is_active"] == true
            && link["from_table"].as_str() == Some(source)
            && link["to_table"].as_str() == Some(&request.table)
    });
    let (Some(link), None) = (links.next(), links.next()) else {
        return Err(RELATIONSHIP_UNSUPPORTED);
    };
    if link["cardinality"] != "many_to_one" || link["cross_filter"] != "onedirection" {
        return Err(RELATIONSHIP_UNSUPPORTED);
    }
    Ok([
        single_column(&link["to_columns"])?,
        single_column(&link["from_columns"])?,
    ])
}

fn grouped(request: &Request, source: String, max_rows: u64, mut step: Step) -> Planned<Step> {
    let relationship = relationship(request, &source)?;
    let extra = select(&request.fields, "calculated")?;
    let calculated = formulas(&extra)?;
    let mut keys: HashSet<String> = step.bindings.iter().map(|item| item.key.clone()).collect();
    for field in &extra {
        if !keys.insert(field.name.to_owned()) {
            return Err(CONFLICT);
        }
        step.bindings.push(field.binding()?);
    }
    step.request = json!({
        "expression": request.expression,
        "max_rows": max_rows,
        "calculated": calculated,
        "relationship": relationship,
    });
    step.source = Some(source);
    Ok(step)
}

pub fn plan(request: &Request) -> Planned<Step> {
    let bindings = declared(request)?;
    let expression = request.expression.as_str();
    let width = u64::try_from(bindings.len()).map_err(|_| super::BUDGET)?;
    let max_rows = request.remaining_rows.min(request.remaining_cells / width);
    let mut step = Step {
        worker: "constructed_table",
        request: json!({"expression": expression, "max_rows": max_rows}),
        bindings,
        source: None,
        next: None,
    };
    if !constructed(expression) {
        let source = dependency(expression)?;
        if !request.datasets.contains(&source) {
            return Err(DEPENDENCY_MISSING);
        }
        if call("CALENDAR").is_match(expression) {
            step.worker = "calendar_table";
            step.request["today"] = json!(request.today);
        } else {
            step.worker = "project_table";
            if call("ADDCOLUMNS").is_match(expression) {
                return grouped(request, source, max_rows, step);
            }
            step.request["calculated"] = json!([]);
            step.request["relationship"] = Value::Null;
        }
        step.source = Some(source);
    }
    let appended = columns::append(
        &request.table,
        &request.fields,
        request.today.as_deref(),
        step.bindings.iter().map(|binding| binding.name.as_str()),
    );
    step.next = match appended {
        Ok(None) => None,
        appended => Some(Box::new(Outcome::from(appended))),
    };
    Ok(step)
}
