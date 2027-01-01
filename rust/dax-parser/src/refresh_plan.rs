use serde::{Deserialize, Serialize};
use serde_json::Value;

mod columns;
mod fields;
mod table;
#[cfg(test)]
mod tests;
mod text;

pub use columns::{Request as ColumnsRequest, column_worker};
pub use fields::{Binding, INVALID, Planned};
pub use table::Request as TableRequest;
pub use table::partition_dependency;

pub const BYTES: usize = 64 * 1024 * 1024;
pub const BUDGET: &str = "hydration_budget";

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    CalculatedColumns(columns::Request),
    CalculatedTable(table::Request),
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Step {
    pub worker: &'static str,
    pub request: Value,
    pub bindings: Vec<Binding>,
    pub source: Option<String>,
    pub next: Option<Box<Outcome>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Plan(Option<Step>),
    Error(&'static str),
}

impl From<Planned<Option<Step>>> for Outcome {
    fn from(planned: Planned<Option<Step>>) -> Self {
        planned.map_or_else(Self::Error, Self::Plan)
    }
}

pub fn plan_columns(request: &ColumnsRequest) -> Planned<Option<Step>> {
    columns::plan(request)
}

pub fn plan_table(request: &TableRequest) -> Planned<Step> {
    table::plan(request)
}

fn plan(input: &[u8]) -> Planned<Option<Step>> {
    if input.len() > BYTES {
        return Err(BUDGET);
    }
    let request: Request = serde_json::from_slice(input).map_err(|_| INVALID)?;
    match request {
        Request::CalculatedColumns(request) => columns::plan(&request),
        Request::CalculatedTable(request) => table::plan(&request).map(Some),
    }
}

fn encode(outcome: &Outcome) -> Planned<Vec<u8>> {
    let output = serde_json::to_vec(outcome).map_err(|_| INVALID)?;
    if output.len() > BYTES {
        return Err(BUDGET);
    }
    Ok(output)
}

pub fn respond(input: &[u8]) -> Vec<u8> {
    encode(&plan(input).into())
        .unwrap_or_else(|reason| format!(r#"{{"error":"{reason}"}}"#).into_bytes())
}

#[cfg(test)]
fn run(input: &[u8]) -> Vec<u8> {
    respond(input)
}
