use crate::calculated_columns::formula::{Catalog, Formula};
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

pub enum Op {
    Row(Box<Formula>),
    Format(usize),
    Lookup,
    Path,
    Length,
    Item(usize),
    Millis,
    Duration,
    DenseRank,
    SinceMin,
    Label,
}

pub struct Plan {
    pub op: Op,
    pub inputs: Vec<usize>,
}

static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"//[^\r\n]*|\[[^\[\]\r\n]+\]|'[^'\r\n]+'|"[^"\r\n]*"|[A-Z_][A-Z_0-9]*|[0-9]+|[(),&=*-]"#,
    )
    .unwrap()
});

fn variable(token: &str) -> bool {
    token.starts_with('_') && token.len() > 1
}

fn is_table(token: &str, table: &str) -> bool {
    token
        .strip_prefix('\'')
        .and_then(|t| t.strip_suffix('\''))
        .unwrap_or(token)
        == table
}

pub fn plans(
    request: &super::Request,
    names: &HashMap<String, usize>,
) -> Option<(Vec<Plan>, usize)> {
    let parsed: Vec<_> = request
        .calculated
        .iter()
        .map(|c| parse(&c.expression, &request.table, names))
        .collect();
    if parsed.iter().all(Option::is_some) {
        return Some((parsed.into_iter().flatten().collect(), 0));
    }
    if !parsed.iter().flatten().any(|plan| {
        matches!(
            plan.op,
            Op::Lookup | Op::Path | Op::Item(_) | Op::Length | Op::DenseRank
        )
    }) {
        return None;
    }
    let columns = request
        .columns
        .iter()
        .chain(request.calculated.iter().map(|c| &c.name));
    let catalog = Catalog::new(
        &request.table,
        columns.map(String::as_str),
        crate::calculated_columns::today(request.today.as_deref()).ok()?,
    )
    .ok()?;
    let mut cost = 0;
    let mut plans = Vec::with_capacity(parsed.len());
    for (plan, calculation) in parsed.into_iter().zip(&request.calculated) {
        if let Some(plan) = plan {
            plans.push(plan);
        } else {
            if calculation.expression.len() > 4096 {
                return None;
            }
            let formula = Formula::parse(&calculation.expression, &catalog).ok()?;
            cost += formula.cost;
            plans.push(Plan {
                inputs: formula.references.clone(),
                op: Op::Row(Box::new(formula)),
            });
        }
    }
    Some((plans, cost))
}

fn parse(expression: &str, table: &str, names: &HashMap<String, usize>) -> Option<Plan> {
    if expression.len() > 4096 {
        return None;
    }
    let source = expression.to_ascii_uppercase();
    let table = table.to_ascii_uppercase();
    let mut end = 0;
    let mut tokens = Vec::new();
    for found in TOKEN.find_iter(&source) {
        if !source[end..found.start()].trim().is_empty() || tokens.len() >= 100 {
            return None;
        }
        end = found.end();
        let token = found.as_str();
        if !token.starts_with("//") {
            tokens.push(token);
        }
    }
    if !source[end..].trim().is_empty() {
        return None;
    }
    let mut args = Vec::new();
    let mut shape = Vec::new();
    let mut tokens = tokens.into_iter().peekable();
    while let Some(mut token) = tokens.next() {
        if is_table(token, &table) && tokens.peek().is_some_and(|t| t.starts_with('[')) {
            token = tokens.next()?;
        }
        if let Some(name) = token.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            args.push(*names.get(name)?);
            shape.push("[]");
        } else {
            shape.push(token);
        }
    }
    let op = match shape.as_slice() {
        ["FORMAT", "(", "[]", ",", mask, ")"] => {
            let zeros = mask.strip_prefix('"')?.strip_suffix('"')?;
            if !(1..=18).contains(&zeros.len()) || !zeros.bytes().all(|b| b == b'0') {
                return None;
            }
            Op::Format(zeros.len())
        }
        ["LOOKUPVALUE", "(", "[]", ",", "[]", ",", "[]", ")"] => Op::Lookup,
        ["PATH", "(", "[]", ",", "[]", ")"] => Op::Path,
        ["PATHLENGTH", "(", "[]", ")"] => Op::Length,
        ["PATHITEM", "(", "[]", ",", position, ",", "INTEGER", ")"] => {
            let index = position.parse::<usize>().ok()?.checked_sub(1)?;
            Op::Item(index)
        }
        ["[]", "*", "86400000"] => Op::Millis,
        [
            "IF",
            "(",
            "ISBLANK",
            "(",
            "[]",
            ")",
            ",",
            "BLANK",
            "(",
            ")",
            ",",
            "(",
            "[]",
            "-",
            "[]",
            ")",
            "*",
            "86400000",
            ")",
        ] if args[0] == args[1] => {
            args.remove(0);
            Op::Duration
        }
        [
            "RANKX",
            "(",
            target,
            ",",
            "[]",
            "&",
            "[]",
            ",",
            "[]",
            "&",
            "[]",
            ",",
            "ASC",
            ",",
            "DENSE",
            ")",
        ] if is_table(target, &table) && args[..2] == args[2..] => {
            args.truncate(2);
            Op::DenseRank
        }
        [
            "VAR",
            group,
            "=",
            "[]",
            "RETURN",
            "[]",
            "-",
            "CALCULATE",
            "(",
            "MIN",
            "(",
            "[]",
            ")",
            ",",
            "FILTER",
            "(",
            "ALL",
            "(",
            target,
            ")",
            ",",
            "[]",
            "=",
            reference,
            ")",
            ")",
        ] if is_table(target, &table)
            && variable(group)
            && group == reference
            && args[0] == args[3]
            && args[1] == args[2] =>
        {
            args.truncate(2);
            Op::SinceMin
        }
        [
            "VAR",
            space,
            "=",
            "UNICHAR",
            "(",
            "160",
            ")",
            "VAR",
            indent,
            "=",
            "REPT",
            "(",
            char_ref,
            ",",
            "[]",
            "*",
            "4",
            ")",
            "RETURN",
            "[]",
            "&",
            indent_ref,
            "&",
            "[]",
            "&",
            "\": \"",
            "&",
            "[]",
        ] if variable(space)
            && variable(indent)
            && space != indent
            && space == char_ref
            && indent == indent_ref =>
        {
            Op::Label
        }
        _ => return None,
    };
    Some(Plan { op, inputs: args })
}
