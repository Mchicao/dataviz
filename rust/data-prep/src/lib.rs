pub mod error;
pub mod limits;
pub mod request;
mod response;
mod steps;
pub mod table;
pub mod value;

use error::{PrepError, code};
use limits::{
    DEFAULT_SAMPLE_ROWS, MAX_OUTPUT_CSV_BYTES, MAX_SAMPLE_ROWS, MAX_SOURCE_BYTES, MAX_STEPS,
    MAX_TABLES, MAX_WORKING_BYTES,
};
use request::Request;
use steps::{Sources, run_steps};
use table::{parse_csv, write_csv};
use value::valid_name;

fn validate(request: &Request) -> Result<(usize, usize), PrepError> {
    if request.steps.len() > MAX_STEPS {
        return Err(PrepError::new(
            code::STEP_LIMIT,
            "The request exceeds 64 steps.",
        ));
    }
    let limit = request.limit.unwrap_or(DEFAULT_SAMPLE_ROWS);
    if !(1..=MAX_SAMPLE_ROWS).contains(&limit) {
        return Err(PrepError::new(
            code::INVALID_REQUEST,
            "The sample limit must be between 1 and 100.",
        ));
    }
    let tables = request
        .tables
        .as_ref()
        .map_or(&[][..], |tables| &tables.0[..]);
    if tables.len() > MAX_TABLES {
        return Err(PrepError::new(
            code::INVALID_REQUEST,
            "The request exceeds 16 auxiliary tables.",
        ));
    }
    if tables.iter().any(|(alias, _)| !valid_name(alias)) {
        return Err(PrepError::new(
            code::INVALID_REQUEST,
            "Table aliases must be non-blank, at most 128 characters and free of control characters.",
        ));
    }
    let source_bytes = tables
        .iter()
        .fold(request.csv_text.len(), |total, (_, text)| {
            total.saturating_add(text.len())
        });
    if source_bytes > MAX_SOURCE_BYTES {
        return Err(PrepError::new(
            code::SOURCE_TOO_LARGE,
            "The combined source CSV text exceeds 8 MiB.",
        ));
    }
    let offset = request
        .offset
        .map_or(0, |offset| usize::try_from(offset).unwrap_or(usize::MAX));
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    Ok((offset, limit))
}

pub fn transform(request: &Request) -> Result<Vec<u8>, PrepError> {
    let (offset, limit) = validate(request)?;
    let tables = request
        .tables
        .as_ref()
        .map_or(&[][..], |tables| &tables.0[..]);
    let mut sources = Sources::new(tables);
    let table = parse_csv(&request.csv_text, MAX_WORKING_BYTES)?;
    let table = run_steps(table, &request.steps, &mut sources)?;
    let csv_text = write_csv(&table, MAX_OUTPUT_CSV_BYTES)?;
    let csv_text = request.include_csv.unwrap_or(false).then_some(csv_text);
    response::render(&table, offset, limit, csv_text)
}
