use serde::{Deserialize, Serialize};
use serde_json::Value;

mod scalar;
#[cfg(test)]
mod tests;
mod timing;

use scalar::{Budget, Expr, Parser, index};

pub const BYTES: usize = 8 * 1024 * 1024;
const CELLS: usize = 250_000;
const TEXT: usize = 4096;
const INPUT_TEXT: usize = 64 * 1024;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub expression: String,
    pub source: Source,
    pub max_rows: usize,
    pub calculated: Vec<Calculation>,
    pub relationship: Option<[String; 2]>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub table: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Calculation {
    pub name: String,
    pub expression: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Output {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && name.trim() == name
        && !name.chars().any(char::is_control)
}

fn add(columns: &mut Vec<String>, name: String) -> Option<()> {
    if !valid(&name) || columns.len() >= 256 || index(columns, &name).is_some() {
        return None;
    }
    columns.push(name);
    Some(())
}

fn input(p: &mut Parser, source: &Source) -> Option<Option<Expr>> {
    let filter = p.take("FILTER");
    if filter {
        p.require("(")?;
    }
    let values = p.take("VALUES");
    if values {
        p.require("(")?;
    }
    p.table(source)?;
    if values {
        p.require(")")?;
    }
    if filter {
        p.require(",")?;
        let predicate = p.expr(source, &source.columns)?;
        p.require(")")?;
        Some(Some(predicate))
    } else {
        Some(None)
    }
}

fn pairs(
    p: &mut Parser,
    source: &Source,
    fields: &[String],
    names: &mut Vec<String>,
) -> Option<Vec<Expr>> {
    let mut expressions = Vec::new();
    loop {
        p.require(",")?;
        add(names, p.name()?)?;
        p.require(",")?;
        expressions.push(p.expr(source, fields)?);
        if p.take(")") {
            return Some(expressions);
        }
    }
}

struct Projection {
    filter: Option<Expr>,
    extra: Vec<Expr>,
    select: Vec<Expr>,
}

fn projection(p: &mut Parser, source: &Source, output: &mut Output) -> Option<Projection> {
    let mut fields = source.columns.clone();
    let (filter, extra) = if p.take("VAR") {
        let variable = p.variable()?;
        p.sequence(&["=", "ADDCOLUMNS", "("])?;
        let filter = input(p, source)?;
        let extra = pairs(p, source, &source.columns, &mut fields)?;
        p.sequence(&["RETURN", "SELECTCOLUMNS", "(", variable])?;
        (filter, extra)
    } else {
        p.sequence(&["SELECTCOLUMNS", "("])?;
        (input(p, source)?, Vec::new())
    };
    let mut names = Vec::new();
    let select = pairs(p, source, &fields, &mut names)?;
    if output.columns.is_empty() {
        output.columns = names;
    } else if names.len() != output.columns.len() {
        return None;
    }
    Some(Projection {
        filter,
        extra,
        select,
    })
}

fn compute(mut request: Request) -> Option<Output> {
    let source = &mut request.source;
    if !valid(&source.table)
        || source.columns.is_empty()
        || source.columns.len() > 256
        || source.rows.len().checked_mul(source.columns.len())? > CELLS
        || request.max_rows == 0
        || request.calculated.len() > 32
        || source
            .columns
            .iter()
            .enumerate()
            .any(|(i, n)| !valid(n) || index(&source.columns, n) != Some(i))
        || source.rows.iter().any(|row| {
            row.len() != source.columns.len()
                || row.iter().any(|v| match v {
                    Value::Array(_) | Value::Object(_) => true,
                    Value::Number(n) => {
                        n.as_str().len() > 64 || !n.as_f64().is_some_and(f64::is_finite)
                    }
                    Value::String(s) => s.len() > INPUT_TEXT,
                    _ => false,
                })
        })
    {
        return None;
    }
    let mut p = Parser::new(&request.expression)?;
    let mut output = Output::default();
    let union = p.take("UNION");
    if union {
        p.require("(")?;
    }
    let mut plans = vec![projection(&mut p, source, &mut output)?];
    if union {
        while p.take(",") {
            plans.push(projection(&mut p, source, &mut output)?);
        }
        if plans.len() < 2 {
            return None;
        }
        p.require(")")?;
    }
    p.done()?;
    let mut budget = Budget::new();
    let width = output.columns.len() + request.calculated.len();
    let limit = request.max_rows.min(CELLS / width);
    let mut remaining = BYTES;
    for plan in plans {
        for row in &mut source.rows {
            if let Some(filter) = &plan.filter
                && !filter.eval(row, &mut budget)?.as_bool()?
            {
                continue;
            }
            if output.rows.len() >= limit {
                return None;
            }
            for expr in &plan.extra {
                row.push(expr.eval(row, &mut budget)?);
            }
            let mut projected = Vec::with_capacity(width);
            for expr in &plan.select {
                let value = expr.eval(row, &mut budget)?;
                if let Some(s) = value.as_str() {
                    remaining = remaining.checked_sub(s.len())?;
                }
                projected.push(value);
            }
            row.truncate(source.columns.len());
            output.rows.push(projected);
        }
    }
    match request.relationship {
        None if request.calculated.is_empty() => (),
        Some(relation) if !request.calculated.is_empty() && !union => {
            timing::calculate(
                &mut output,
                source,
                relation,
                request.calculated,
                &mut budget,
            )?;
        }
        _ => return None,
    }
    Some(output)
}

pub fn compute_typed(request: Request) -> Option<Output> {
    compute(request)
}

pub fn respond(bytes: &[u8]) -> Vec<u8> {
    if bytes.len() <= BYTES
        && let Ok(request) = serde_json::from_slice(bytes)
        && let Some(output) = compute(request)
        && let Ok(result) = serde_json::to_vec(&output)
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
