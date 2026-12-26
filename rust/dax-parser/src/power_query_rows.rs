use chrono::{DateTime, FixedOffset};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;

pub const BYTES: usize = 96 * 1024 * 1024;
pub const CELLS: usize = 2_000_000;
pub const MAX_EXACT: i64 = 1 << 53;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Index {
        count: usize,
        initial: i64,
        step: i64,
    },
    Distinct {
        keys: Vec<Vec<Value>>,
    },
    Sort {
        timestamps: Vec<Option<String>>,
    },
}

#[derive(Clone, Debug, Hash, Eq, PartialEq)]
pub enum Key {
    Null,
    Logical(bool),
    Number(u64),
    Text(String),
}

pub fn index_values(count: usize, initial: i64, step: i64) -> Option<Vec<i64>> {
    if count > CELLS {
        return None;
    }
    (0..count as i64)
        .map(|i| {
            let value = initial.checked_add(step.checked_mul(i)?)?;
            (-MAX_EXACT..=MAX_EXACT).contains(&value).then_some(value)
        })
        .collect()
}

pub fn distinct_positions(keys: Vec<Vec<Key>>) -> Option<Vec<usize>> {
    let width = keys.first().map_or(1, Vec::len);
    if width == 0 || width.checked_mul(keys.len())? > CELLS {
        return None;
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for (i, row) in keys.into_iter().enumerate() {
        if row.len() != width {
            return None;
        }
        if seen.insert(row) {
            result.push(i);
        }
    }
    Some(result)
}

pub fn sort_timestamps(timestamps: &[Option<DateTime<FixedOffset>>]) -> Option<Vec<usize>> {
    if timestamps.len() > CELLS {
        return None;
    }
    let mut entries = Vec::with_capacity(timestamps.len());
    for (i, time) in timestamps.iter().enumerate() {
        if time.is_some_and(|x| x.offset().local_minus_utc() != 0) {
            return None;
        }
        entries.push((*time, i));
    }
    entries.sort_unstable();
    Some(entries.into_iter().map(|(_, i)| i).collect())
}

fn key(value: Value) -> Option<Key> {
    match value {
        Value::Null => Some(Key::Null),
        Value::Bool(b) => Some(Key::Logical(b)),
        Value::String(s) => Some(Key::Text(s)),
        Value::Number(n) => {
            let x = n.as_str().parse::<f64>().ok()?;
            (x.abs() <= MAX_EXACT as f64)
                .then(|| Key::Number(if x == 0.0 { 0 } else { x.to_bits() }))
        }
        _ => None,
    }
}

fn evaluate(request: Request) -> Option<Vec<i64>> {
    match request {
        Request::Index {
            count,
            initial,
            step,
        } => index_values(count, initial, step),
        Request::Distinct { keys } => {
            let width = keys.first().map_or(1, Vec::len);
            if width == 0 || width.checked_mul(keys.len())? > CELLS {
                return None;
            }
            let mut converted = Vec::with_capacity(keys.len());
            for row in keys {
                if row.len() != width {
                    return None;
                }
                converted.push(row.into_iter().map(key).collect::<Option<Vec<_>>>()?);
            }
            Some(
                distinct_positions(converted)?
                    .into_iter()
                    .map(|i| i as i64)
                    .collect(),
            )
        }
        Request::Sort { timestamps } => {
            if timestamps.len() > CELLS {
                return None;
            }
            let mut parsed = Vec::with_capacity(timestamps.len());
            for text in timestamps {
                let time = text
                    .as_deref()
                    .map(DateTime::parse_from_rfc3339)
                    .transpose()
                    .ok()?;
                if time.is_some_and(|x| x.offset().local_minus_utc() != 0) {
                    return None;
                }
                parsed.push(time);
            }
            Some(
                sort_timestamps(&parsed)?
                    .into_iter()
                    .map(|i| i as i64)
                    .collect(),
            )
        }
    }
}

pub fn respond(input: &[u8]) -> Vec<u8> {
    (input.len() <= BYTES)
        .then(|| serde_json::from_slice(input).ok())
        .flatten()
        .and_then(evaluate)
        .and_then(|rows| serde_json::to_vec(&rows).ok())
        .unwrap_or_else(|| b"null".to_vec())
}

#[cfg(test)]
fn run(input: &[u8]) -> Vec<u8> {
    respond(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_keeps_first_row_and_exact_numeric_equivalence() {
        assert_eq!(
            run(br#"{"distinct":{"keys":[[1,0],[1.0,-0.0],[true,0],[null,0],["1",0],[1,1]]}}"#),
            b"[0,2,3,4,5]"
        );
        assert_eq!(run(br#"{"distinct":{"keys":[[1],[1,2]]}}"#), b"null");
        assert_eq!(run(br#"{"distinct":{"keys":[[{}]]}}"#), b"null");
    }

    #[test]
    fn timestamps_are_stable_and_nulls_first() {
        assert_eq!(run(br#"{"sort":{"timestamps":["2026-01-01T00:00:00.000000002Z",null,"2026-01-01T00:00:00.000000001+00:00","2026-01-01T00:00:00.000000001Z"]}}"#), b"[1,2,3,0]");
        assert_eq!(run(br#"{"sort":{"timestamps":["invalid"]}}"#), b"null");
    }

    #[test]
    fn indices_never_round_or_wrap() {
        assert_eq!(
            run(br#"{"index":{"count":3,"initial":4,"step":-3}}"#),
            b"[4,1,-2]"
        );
        assert_eq!(
            run(br#"{"index":{"count":2,"initial":9007199254740992,"step":1}}"#),
            b"null"
        );
        assert_eq!(
            run(br#"{"index":{"count":2000001,"initial":0,"step":1}}"#),
            b"null"
        );
    }
}
