use super::scalar::{Budget, Expr, Parser, index, numeric};
use super::{Calculation, Output, Source, add};
use serde_json::Value;
use std::collections::HashMap;

struct Span {
    end: usize,
    start: usize,
    guard: bool,
    filter: Expr,
}

fn bound(p: &mut Parser, source: &Source, op: &str) -> Option<usize> {
    p.sequence(&[op, "("])?;
    let i = p.column(source, &source.columns)?;
    p.require(")")?;
    Some(i)
}

fn span(p: &mut Parser, source: &Source) -> Option<Span> {
    p.require("(")?;
    let guard = p.take("VAR");
    let (end, start) = if guard {
        let high = p.variable()?;
        p.require("=")?;
        let end = bound(p, source, "MAX")?;
        p.require("VAR")?;
        let low = p.variable()?;
        if high.eq_ignore_ascii_case(low) {
            return None;
        }
        p.require("=")?;
        let start = bound(p, source, "MIN")?;
        p.sequence(&[
            "RETURN", "IF", "(", "ISBLANK", "(", high, ")", ",", "BLANK", "(", ")", ",", high, "-",
            low, ")",
        ])?;
        (end, start)
    } else {
        let end = bound(p, source, "MAX")?;
        p.require("-")?;
        (end, bound(p, source, "MIN")?)
    };
    p.sequence(&[",", "KEEPFILTERS", "(", "FILTER", "("])?;
    p.table(source)?;
    p.require(",")?;
    let filter = p.expr(source, &source.columns)?;
    p.sequence(&[")", ")", ")"])?;
    p.done()?;
    Some(Span {
        end,
        start,
        guard,
        filter,
    })
}

#[derive(Default)]
struct Bounds {
    end: Option<f64>,
    start: Option<f64>,
}

impl Bounds {
    fn include(&mut self, row: &[Value], span: &Span) -> Option<()> {
        if !row[span.end].is_null() {
            let n = row[span.end].as_f64()?;
            self.end = Some(self.end.map_or(n, |end| end.max(n)));
        }
        if !row[span.start].is_null() {
            let n = row[span.start].as_f64()?;
            self.start = Some(self.start.map_or(n, |start| start.min(n)));
        }
        Some(())
    }

    fn value(self, guard: bool) -> Option<Value> {
        if self.end.is_none() && (guard || self.start.is_none()) {
            return Some(Value::Null);
        }
        numeric(self.end.unwrap_or_default() - self.start.unwrap_or_default())
    }
}

fn key(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        return (!s.is_empty() && s.is_ascii()).then(|| format!("s{}", s.to_ascii_uppercase()));
    }
    let n = v.as_f64()?;
    (n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0).then(|| format!("n{}", n as i64))
}

fn groups(output: &Output, source: &Source, relation: [String; 2]) -> Option<Vec<Vec<usize>>> {
    let target = index(&output.columns, &relation[0])?;
    let foreign = index(&source.columns, &relation[1])?;
    let mut ids = HashMap::new();
    let mut groups = vec![Vec::new(); output.rows.len()];
    for (i, row) in output.rows.iter().enumerate() {
        if ids.insert(key(&row[target])?, i).is_some() {
            return None;
        }
    }
    for (i, row) in source.rows.iter().enumerate() {
        if let Some(&group) = ids.get(&key(&row[foreign])?) {
            groups[group].push(i);
        }
    }
    Some(groups)
}

pub(super) fn calculate(
    output: &mut Output,
    source: &Source,
    relation: [String; 2],
    calculated: Vec<Calculation>,
    budget: &mut Budget,
) -> Option<()> {
    let groups = groups(output, source, relation)?;
    let base = output.columns.len();
    for calc in &calculated {
        add(&mut output.columns, calc.name.clone())?;
    }
    for row in &mut output.rows {
        row.resize(output.columns.len(), Value::Null);
    }
    let mut pending = Vec::new();
    let mut ready = vec![true; output.columns.len()];
    for (i, calc) in calculated.iter().enumerate() {
        let mut p = Parser::new(&calc.expression)?;
        let target = base + i;
        if p.take("CALCULATE") {
            let span = span(&mut p, source)?;
            for (row, group) in output.rows.iter_mut().zip(&groups) {
                let mut bounds = Bounds::default();
                for &j in group {
                    let event = &source.rows[j];
                    if span.filter.eval(event, budget)?.as_bool()? {
                        bounds.include(event, &span)?;
                    }
                }
                row[target] = bounds.value(span.guard)?;
            }
        } else {
            let expr = p.expr(source, &output.columns)?;
            p.done()?;
            ready[target] = false;
            pending.push((target, expr, p.refs));
        }
    }
    while !pending.is_empty() {
        let next = pending
            .iter()
            .position(|(_, _, refs)| refs.iter().all(|&i| ready[i]))?;
        let (target, expr, _) = pending.swap_remove(next);
        for row in &mut output.rows {
            let value = expr.eval(row, budget)?;
            if !value.is_null() && !value.is_number() {
                return None;
            }
            row[target] = value;
        }
        ready[target] = true;
    }
    Some(())
}
