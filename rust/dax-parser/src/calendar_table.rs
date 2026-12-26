use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

mod syntax;
mod value;

#[cfg(test)]
mod tests;

pub const BYTES: usize = 32 * 1024 * 1024;
const CELLS: usize = 4_000_000;
const ROWS: usize = 100_000;
const STEPS: usize = 50_000_000;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub expression: String,
    pub today: Option<String>,
    pub source: Source,
    pub max_rows: usize,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub table: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Response {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

impl Source {
    fn valid(&self) -> bool {
        let width = self.columns.len();
        let mut names = HashSet::new();
        !self.table.is_empty()
            && self
                .rows
                .len()
                .checked_mul(width)
                .is_some_and(|cells| cells <= CELLS)
            && self
                .columns
                .iter()
                .all(|name| !name.is_empty() && names.insert(name.to_lowercase()))
            && self.rows.iter().all(|row| {
                row.len() == width && !row.iter().any(|cell| cell.is_array() || cell.is_object())
            })
    }
}

fn compute(request: &Request) -> Option<Response> {
    if !request.source.valid() {
        return None;
    }
    let today = match &request.today {
        Some(raw) if raw.len() == 10 => Some(value::parse_date(raw)?),
        Some(_) => return None,
        None => None,
    };
    let mut budget = STEPS;
    let table = syntax::parse(
        &request.expression,
        &request.source,
        today.as_ref(),
        &mut budget,
    )?;
    let rows = table.rows(today.as_ref(), request.max_rows.min(ROWS), &mut budget)?;
    Some(Response {
        columns: table.names(),
        rows,
    })
}

pub fn compute_typed(request: &Request) -> Option<Response> {
    compute(request)
}

pub fn respond(bytes: &[u8]) -> Vec<u8> {
    if bytes.len() <= BYTES
        && let Ok(request) = serde_json::from_slice(bytes)
        && let Some(response) = compute(&request)
        && let Ok(result) = serde_json::to_vec(&response)
        && result.len() <= BYTES
    {
        return result;
    }
    br#"{"error":"unsupported"}"#.to_vec()
}

#[cfg(test)]
fn run(bytes: &[u8]) -> Vec<u8> {
    respond(bytes)
}
