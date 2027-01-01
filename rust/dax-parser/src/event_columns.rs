use crate::calculated_columns::RowBudget;
use crate::calculated_columns::value::{Outcome, Scalar, load, unify};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Timelike};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Instant;

mod expression;

#[cfg(test)]
mod tests;

use expression::{Op, Plan};

pub const BYTES: usize = 8 * 1024 * 1024;
const CELLS: usize = 250_000;
const TEXT: usize = 4096;
const DEPTH: usize = 128;
const DAY_MS: f64 = 86_400_000.0;
type Column = Vec<Value>;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub table: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub calculated: Vec<Calculation>,
    pub today: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Calculation {
    pub name: String,
    pub expression: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Response {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

fn date_serial(raw: &str) -> Option<f64> {
    let dt = if raw.len() == 10 {
        raw.parse::<NaiveDate>().ok()?.and_hms_opt(0, 0, 0)?
    } else {
        DateTime::parse_from_rfc3339(raw)
            .map(|dt| dt.naive_utc())
            .or_else(|_| NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%.f"))
            .or_else(|_| NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f"))
            .ok()?
    };
    let epoch = NaiveDate::from_ymd_opt(1899, 12, 30)?;
    if dt.date() < epoch || dt.nanosecond() >= 1_000_000_000 {
        return None;
    }
    let days = (dt.date() - epoch).num_days();
    let nanos =
        u64::from(dt.num_seconds_from_midnight()) * 1_000_000_000 + u64::from(dt.nanosecond());
    Some(days as f64 + nanos as f64 / 86_400_000_000_000.0)
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}

fn integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        let n = number(value)?;
        (n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0).then_some(n as i64)
    })
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| s.len() <= TEXT)
}

fn key(value: &Value) -> Option<String> {
    if value.is_number() {
        return Some(format!("n{}", integer(value)?));
    }
    let s = text(value)?;
    (!s.is_empty() && s.is_ascii()).then(|| format!("s{}", s.to_ascii_uppercase()))
}

fn unique_keys(values: &[Value]) -> Option<HashMap<String, usize>> {
    let mut index = HashMap::new();
    for (i, value) in values.iter().enumerate() {
        if index.insert(key(value)?, i).is_some() {
            return None;
        }
    }
    Some(index)
}

fn lookup(values: &[Value], ids: &[Value], parents: &[Value]) -> Option<Column> {
    let index = unique_keys(ids)?;
    let mut remaining = BYTES;
    parents
        .iter()
        .map(|parent| {
            if parent.is_null() {
                return Some(Value::Null);
            }
            let Some(&i) = index.get(&key(parent)?) else {
                return Some(Value::Null);
            };
            let value = &values[i];
            if let Some(s) = value.as_str() {
                remaining = remaining.checked_sub(s.len())?;
            }
            Some(value.clone())
        })
        .collect()
}

fn paths(ids: &[Value], parents: &[Value]) -> Option<Column> {
    let index = unique_keys(ids)?;
    let links = parents
        .iter()
        .map(|parent| {
            if parent.is_null() {
                Some(None)
            } else {
                Some(Some(*index.get(&key(parent)?)?))
            }
        })
        .collect::<Option<Vec<_>>>()?;
    let labels = ids
        .iter()
        .map(|id| {
            if id.is_number() {
                return Some(integer(id)?.to_string());
            }
            let s = text(id)?;
            (!s.contains('|')).then(|| s.to_owned())
        })
        .collect::<Option<Vec<_>>>()?;
    let mut remaining = BYTES;
    (0..ids.len())
        .map(|i| {
            let mut chain = Vec::new();
            let mut node = Some(i);
            let mut size: usize = 0;
            while let Some(j) = node {
                size += labels[j].len() + usize::from(!chain.is_empty());
                if chain.len() >= DEPTH || size > TEXT {
                    return None;
                }
                chain.push(labels[j].as_str());
                node = links[j];
            }
            remaining = remaining.checked_sub(size)?;
            chain.reverse();
            Some(Value::String(chain.join("|")))
        })
        .collect()
}

fn rank_key(value: &Value, path: &Value) -> Option<String> {
    let n = number(value)?;
    let suffix = text(path)?;
    if !(0.0..1e15).contains(&n) || !suffix.is_ascii() {
        return None;
    }
    let digits = n.trunc().to_string().len();
    let mut prefix = format!("{:.*}", 15 - digits, n);
    if prefix.contains('.') {
        prefix.truncate(prefix.trim_end_matches('0').trim_end_matches('.').len());
    }
    prefix.push_str(&suffix.to_ascii_uppercase());
    Some(prefix)
}

fn rank(times: &[Value], paths: &[Value]) -> Option<Column> {
    let mut keys = times
        .iter()
        .zip(paths)
        .enumerate()
        .map(|(i, (t, p))| Some((rank_key(t, p)?, i)))
        .collect::<Option<Vec<_>>>()?;
    keys.sort_unstable();
    let mut result = vec![Value::Null; times.len()];
    let mut dense = 0;
    let mut previous = None;
    for (k, i) in &keys {
        if previous != Some(k) {
            dense += 1;
            previous = Some(k);
        }
        result[*i] = Value::from(dense);
    }
    Some(result)
}

fn offsets(groups: &[Value], times: &[Value]) -> Option<Column> {
    let mut minima = HashMap::<String, f64>::new();
    for (group, time) in groups.iter().zip(times) {
        let value = number(time)?;
        minima
            .entry(key(group)?)
            .and_modify(|n| *n = n.min(value))
            .or_insert(value);
    }
    groups
        .iter()
        .zip(times)
        .map(|(group, time)| {
            let delta = number(time)? - minima.get(&key(group)?)?;
            delta.is_finite().then(|| Value::from(delta))
        })
        .collect()
}

fn row_value(op: &Op, inputs: &[&[Value]], i: usize) -> Option<Value> {
    let first = &inputs[0][i];
    match op {
        Op::Format(width) => {
            let n = integer(first)?;
            (n >= 0).then(|| Value::String(format!("{n:0width$}")))
        }
        Op::Length | Op::Item(_) => {
            let path = text(first)?;
            if path.split('|').any(str::is_empty) {
                return None;
            }
            match op {
                Op::Item(index) => match path.split('|').nth(*index) {
                    Some(s) => Some(Value::from(s.parse::<i64>().ok()?)),
                    None => Some(Value::Null),
                },
                _ => Some(Value::from(path.split('|').count())),
            }
        }
        Op::Millis | Op::Duration => {
            if first.is_null() {
                return Some(Value::Null);
            }
            let mut date = date_serial(text(first)?)?;
            if matches!(op, Op::Duration) {
                date -= date_serial(text(&inputs[1][i])?)?;
            }
            Some(Value::from(date * DAY_MS))
        }
        Op::Label => {
            let depth = usize::try_from(integer(first)?).ok()?;
            if depth > DEPTH {
                return None;
            }
            let prefix = text(&inputs[1][i])?;
            let component = text(&inputs[2][i])?;
            let name = text(&inputs[3][i])?;
            let indent = "\u{a0}".repeat(depth * 4);
            Some(Value::String(format!(
                "{prefix}{indent}{component}: {name}"
            )))
        }
        _ => None,
    }
}

fn evaluate(plan: &Plan, columns: &[Option<Column>], row_count: usize) -> Option<Column> {
    let inputs = plan
        .inputs
        .iter()
        .map(|&i| columns[i].as_deref())
        .collect::<Option<Vec<_>>>()?;
    match (&plan.op, inputs.as_slice()) {
        (Op::Lookup, [values, ids, parents]) => lookup(values, ids, parents),
        (Op::Path, [ids, parents]) => paths(ids, parents),
        (Op::DenseRank, [times, paths]) => rank(times, paths),
        (Op::SinceMin, [groups, times]) => offsets(groups, times),
        _ => (0..row_count)
            .map(|i| row_value(&plan.op, &inputs, i))
            .collect(),
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && name.trim() == name
        && !name.chars().any(char::is_control)
}

fn compute(request: Request) -> Option<Response> {
    let started = Instant::now();
    let Request {
        table,
        columns,
        rows,
        calculated,
        today,
    } = &request;
    let row_count = rows.len();
    let base = columns.len();
    let total = base + calculated.len();
    if !valid_name(table)
        || base == 0
        || total > 256
        || !(1..=64).contains(&calculated.len())
        || row_count > 50_000
        || row_count.checked_mul(total)? > CELLS
        || today
            .as_deref()
            .is_some_and(|raw| date_serial(raw).is_none())
    {
        return None;
    }
    let mut names = HashMap::new();
    for (i, name) in columns
        .iter()
        .chain(calculated.iter().map(|c| &c.name))
        .enumerate()
    {
        if !valid_name(name) || names.insert(name.to_ascii_uppercase(), i).is_some() {
            return None;
        }
    }
    let (plans, cost) = expression::plans(&request, &names)?;
    let mut budget = RowBudget::new(started, cost, row_count).ok()?;
    let mut scalars = vec![Vec::new(); total];
    let mut data = vec![Vec::with_capacity(row_count); base];
    for row in request.rows {
        if row.len() != base {
            return None;
        }
        for (column, value) in data.iter_mut().zip(row) {
            match &value {
                Value::String(s) if s.len() <= 65536 => (),
                Value::Number(n) if n.as_str().len() <= 64 && number(&value).is_some() => (),
                Value::Bool(_) | Value::Null => (),
                _ => return None,
            }
            column.push(value);
        }
    }
    let mut data: Vec<_> = data.into_iter().map(Some).collect();
    data.resize(total, None);
    let mut remaining = BYTES;
    for _ in 0..plans.len() {
        let (i, plan) = plans.iter().enumerate().find(|(i, plan)| {
            data[base + i].is_none() && plan.inputs.iter().all(|&j| data[j].is_some())
        })?;
        let values = if let Op::Row(formula) = &plan.op {
            for &j in &plan.inputs {
                if scalars[j].is_empty() {
                    let mut input = data[j]
                        .as_ref()?
                        .iter()
                        .map(Scalar::from_json)
                        .collect::<Outcome<Vec<_>>>()
                        .ok()?;
                    scalars[j] = if j < base || matches!(plans[j - base].op, Op::Lookup) {
                        load(input).ok()?
                    } else {
                        unify(&mut input).ok()?;
                        input
                    };
                }
            }
            scalars[base + i] = budget.evaluate(formula, &scalars, row_count).ok()?;
            scalars[base + i]
                .iter()
                .map(Scalar::to_json)
                .collect::<Outcome<Vec<_>>>()
                .ok()?
        } else {
            evaluate(plan, &data, row_count)?
        };
        for value in &values {
            if let Some(s) = value.as_str() {
                if s.len() > TEXT {
                    return None;
                }
                remaining = remaining.checked_sub(s.len())?;
            }
        }
        data[base + i] = Some(values);
    }
    let mut rows = vec![Vec::new(); row_count];
    for column in data.into_iter().skip(base) {
        for (row, value) in rows.iter_mut().zip(column?) {
            row.push(value);
        }
    }
    Some(Response {
        columns: request.calculated.into_iter().map(|c| c.name).collect(),
        rows,
    })
}

fn request_shape(bytes: &[u8]) -> Option<usize> {
    if bytes.len() > BYTES || bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    let mut quoted = false;
    let mut escaped = false;
    let mut depth = 0_usize;
    let mut objects = 0_usize;
    let mut separators = 0_usize;
    for &byte in bytes {
        if escaped {
            escaped = false;
        } else if byte == b'"' {
            quoted = !quoted;
        } else if quoted {
            escaped = byte == b'\\';
        } else {
            match byte {
                b'{' | b'[' => {
                    depth += 1;
                    objects += usize::from(byte == b'{');
                    if depth > 3 || objects > 65 {
                        return None;
                    }
                }
                b'}' | b']' => depth = depth.checked_sub(1)?,
                b',' => {
                    separators += 1;
                    if separators > CELLS + 512 {
                        return None;
                    }
                }
                _ => (),
            }
        }
    }
    objects.checked_sub(1)
}

pub fn compute_typed(request: Request) -> Option<Response> {
    compute(request)
}

pub fn respond(bytes: &[u8]) -> Vec<u8> {
    if let Some(objects) = request_shape(bytes)
        && let Ok(request) = serde_json::from_slice::<Request>(bytes)
        && objects == request.calculated.len()
        && let Some(response) = compute(request)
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
