use crate::{BUDGET, INVALID, Result, decode, python_whitespace};
use serde::Deserialize;
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

type Item = Rc<Model>;
type Eval = std::result::Result<Item, ()>;

struct Model {
    kind: Kind,
}

enum Kind {
    None,
    Bool(bool),
    Int(String),
    Float(f64),
    Text(String, bool),
    Dict(HashMap<String, Item>),
    List(Vec<Item>),
    Tuple(Vec<Item>),
}

#[derive(Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
enum WireValue {
    None,
    Bool(bool),
    Int(String),
    Float(String),
    Text(String),
    SingleText(String),
    Dict(HashMap<String, usize>),
    List(Vec<usize>),
    Tuple(Vec<usize>),
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Expr {
    Item {
        index: usize,
    },
    Object,
    Bound,
    Attribute {
        object: Box<Expr>,
        key: String,
    },
    Subscript {
        object: Box<Expr>,
        key: Box<Expr>,
    },
    Sequence {
        tuple: bool,
        items: Vec<Expr>,
    },
    Unary {
        op: Unary,
        value: Box<Expr>,
    },
    Boolean {
        stop_on: bool,
        items: Vec<Expr>,
    },
    Compare {
        first: Box<Expr>,
        rest: Vec<(Comparison, Expr)>,
    },
    Len {
        value: Box<Expr>,
    },
    Any {
        collection: Box<Expr>,
        predicate: Box<Expr>,
    },
    Method {
        method: Method,
        receiver: Box<Expr>,
        args: Vec<Expr>,
    },
}

#[derive(Deserialize)]
enum Unary {
    Not,
    UAdd,
    USub,
}

#[derive(Deserialize)]
enum Comparison {
    Eq,
    NotEq,
    Lt,
    LtE,
    Gt,
    GtE,
    In,
    NotIn,
    Is,
    IsNot,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Method {
    Get,
    Lower,
    Upper,
    Strip,
    Startswith,
    Endswith,
}

fn item(kind: Kind) -> Item {
    Rc::new(Model { kind })
}

fn decode_items(records: Vec<WireValue>) -> Result<Vec<Item>> {
    if records.len() > 10_128 {
        return Err(BUDGET);
    }
    let mut items: Vec<(Item, usize)> = Vec::new();
    for record in records {
        let mut depth = 0;
        let mut get = |index: usize| {
            let (item, child_depth) = items.get(index).ok_or(INVALID)?;
            depth = depth.max(child_depth + 1);
            if depth > 32 {
                return Err(BUDGET);
            }
            Ok(item.clone())
        };
        let kind = match record {
            WireValue::None => Kind::None,
            WireValue::Bool(value) => Kind::Bool(value),
            WireValue::Int(value) => {
                let digits = value.strip_prefix('-').unwrap_or(&value);
                if digits.len() > 4_300
                    || digits.is_empty()
                    || !digits.bytes().all(|b| b.is_ascii_digit())
                    || (digits.starts_with('0') && value != "0")
                {
                    return Err(INVALID);
                }
                Kind::Int(value)
            }
            WireValue::Float(value) => Kind::Float(value.parse::<f64>().map_err(|_| INVALID)?),
            WireValue::Text(value) => Kind::Text(value, false),
            WireValue::SingleText(value) => Kind::Text(value, true),
            WireValue::Dict(map) => Kind::Dict(
                map.into_iter()
                    .map(|(key, index)| Ok((key, get(index)?)))
                    .collect::<Result<_>>()?,
            ),
            WireValue::List(indices) => {
                Kind::List(indices.into_iter().map(get).collect::<Result<_>>()?)
            }
            WireValue::Tuple(indices) => {
                Kind::Tuple(indices.into_iter().map(get).collect::<Result<_>>()?)
            }
        };
        items.push((item(kind), depth));
    }
    Ok(items.into_iter().map(|(item, _)| item).collect())
}

fn check_model(value: &Model, budget: &mut (usize, usize), depth: usize) -> Result<()> {
    if depth > 32 {
        return Err(BUDGET);
    }
    budget.0 = budget.0.checked_sub(1).ok_or(BUDGET)?;
    match &value.kind {
        Kind::Text(text, _) => {
            budget.1 = budget.1.checked_sub(text.chars().count()).ok_or(BUDGET)?
        }
        Kind::List(items) | Kind::Tuple(items) => {
            for item in items {
                check_model(item, budget, depth + 1)?;
            }
        }
        Kind::Dict(items) => {
            for (key, item) in items {
                budget.1 = budget.1.checked_sub(key.chars().count()).ok_or(BUDGET)?;
                check_model(item, budget, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn check_expr(expr: &Expr, items: &[Item], bound: bool, budget: &mut usize) -> Result<()> {
    let cost = match expr {
        Expr::Object
        | Expr::Bound
        | Expr::Attribute { .. }
        | Expr::Subscript { .. }
        | Expr::Sequence { .. }
        | Expr::Unary { .. }
        | Expr::Boolean { .. } => 2,
        Expr::Compare { rest, .. } => 1 + rest.len(),
        Expr::Len { .. } | Expr::Method { .. } => 3,
        Expr::Any { .. } => 7,
        Expr::Item { .. } => 1,
    };
    *budget = budget.checked_sub(cost).ok_or(BUDGET)?;
    match expr {
        Expr::Item { index }
            if items.get(*index).is_some_and(|item| {
                !matches!(item.kind, Kind::Dict(_) | Kind::List(_) | Kind::Tuple(_))
            }) =>
        {
            Ok(())
        }
        Expr::Object => Ok(()),
        Expr::Bound if bound => Ok(()),
        Expr::Attribute { object, key } if !key.starts_with('_') => {
            check_expr(object, items, bound, budget)
        }
        Expr::Subscript { object, key } => {
            check_expr(object, items, bound, budget)?;
            check_expr(key, items, bound, budget)
        }
        Expr::Sequence { items: list, .. } | Expr::Boolean { items: list, .. } => {
            if matches!(expr, Expr::Boolean { .. }) && list.len() < 2 {
                return Err(INVALID);
            }
            for child in list {
                check_expr(child, items, bound, budget)?;
            }
            Ok(())
        }
        Expr::Unary { value, .. } | Expr::Len { value } => check_expr(value, items, bound, budget),
        Expr::Compare { first, rest } if !rest.is_empty() => {
            check_expr(first, items, bound, budget)?;
            for (_, child) in rest {
                check_expr(child, items, bound, budget)?;
            }
            Ok(())
        }
        Expr::Any {
            collection,
            predicate,
        } if !bound => {
            check_expr(collection, items, false, budget)?;
            check_expr(predicate, items, true, budget)
        }
        Expr::Method {
            method,
            receiver,
            args,
        } => {
            let arity = match method {
                Method::Get => 1..=2,
                Method::Startswith | Method::Endswith => 1..=1,
                _ => 0..=0,
            };
            if !arity.contains(&args.len()) {
                return Err(INVALID);
            }
            check_expr(receiver, items, bound, budget)?;
            for arg in args {
                check_expr(arg, items, bound, budget)?;
            }
            Ok(())
        }
        _ => Err(INVALID),
    }
}

fn truth(value: &Model) -> bool {
    match &value.kind {
        Kind::None => false,
        Kind::Bool(b) => *b,
        Kind::Int(n) => n != "0",
        Kind::Float(n) => *n != 0.0,
        Kind::Text(s, _) => !s.is_empty(),
        Kind::Dict(map) => !map.is_empty(),
        Kind::List(items) | Kind::Tuple(items) => !items.is_empty(),
    }
}

fn identical(a: &Item, b: &Item) -> bool {
    Rc::ptr_eq(a, b)
        || match (&a.kind, &b.kind) {
            (Kind::None, Kind::None) => true,
            (Kind::Bool(a), Kind::Bool(b)) => a == b,
            (Kind::Int(a), Kind::Int(b)) => {
                a == b && a.parse::<i16>().is_ok_and(|n| (-5..=256).contains(&n))
            }
            (Kind::Text(a, a_single), Kind::Text(b, b_single)) => {
                a == b && (a.is_empty() || (*a_single && *b_single))
            }
            (Kind::Tuple(a), Kind::Tuple(b)) => a.is_empty() && b.is_empty(),
            _ => false,
        }
}

fn int_cmp(a: &str, b: &str) -> Ordering {
    let (a_neg, b_neg) = (a.starts_with('-'), b.starts_with('-'));
    if a_neg != b_neg {
        return a_neg.cmp(&b_neg).reverse();
    }
    let order = a.len().cmp(&b.len()).then_with(|| a.cmp(b));
    if a_neg { order.reverse() } else { order }
}

fn int_float_cmp(i: &str, f: f64) -> Ordering {
    if f.is_infinite() {
        return if f.is_sign_positive() {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let truncated = f.trunc();
    let text = if truncated == 0.0 {
        "0".to_owned()
    } else {
        format!("{truncated:.0}")
    };
    int_cmp(i, &text).then_with(|| truncated.partial_cmp(&f).unwrap_or(Ordering::Equal))
}

fn numeric_cmp(a: &Kind, b: &Kind) -> Option<Ordering> {
    if is_nan(a) || is_nan(b) {
        return None;
    }
    let boolean = |b| if b { "1" } else { "0" };
    match (a, b) {
        (Kind::Int(a), Kind::Int(b)) => Some(int_cmp(a, b)),
        (Kind::Float(a), Kind::Float(b)) => a.partial_cmp(b),
        (Kind::Bool(a), Kind::Bool(b)) => Some(a.cmp(b)),
        (Kind::Bool(a), Kind::Int(b)) => Some(int_cmp(boolean(*a), b)),
        (Kind::Int(a), Kind::Bool(b)) => Some(int_cmp(a, boolean(*b))),
        (Kind::Int(a), Kind::Float(b)) => Some(int_float_cmp(a, *b)),
        (Kind::Bool(a), Kind::Float(b)) => Some(int_float_cmp(boolean(*a), *b)),
        (Kind::Float(a), Kind::Int(b)) => Some(int_float_cmp(b, *a).reverse()),
        (Kind::Float(a), Kind::Bool(b)) => Some(int_float_cmp(boolean(*b), *a).reverse()),
        _ => None,
    }
}

fn is_nan(value: &Kind) -> bool {
    matches!(value, Kind::Float(value) if value.is_nan())
}

fn same_element(a: &Item, b: &Item) -> bool {
    identical(a, b) || equal(a, b)
}

fn equal(a: &Item, b: &Item) -> bool {
    (!is_nan(&a.kind) && identical(a, b))
        || match (&a.kind, &b.kind) {
            (Kind::Text(a, _), Kind::Text(b, _)) => a == b,
            (Kind::List(a), Kind::List(b)) | (Kind::Tuple(a), Kind::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_element(a, b))
            }
            (Kind::Dict(a), Kind::Dict(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .all(|(key, a)| b.get(key).is_some_and(|b| same_element(a, b)))
            }
            (a, b) => numeric_cmp(a, b) == Some(Ordering::Equal),
        }
}

fn ordered(a: &Item, b: &Item) -> std::result::Result<Option<Ordering>, ()> {
    Ok(match (&a.kind, &b.kind) {
        (Kind::Text(a, _), Kind::Text(b, _)) => Some(a.cmp(b)),
        (Kind::List(a), Kind::List(b)) | (Kind::Tuple(a), Kind::Tuple(b)) => {
            for (a, b) in a.iter().zip(b) {
                if !same_element(a, b) {
                    return ordered(a, b);
                }
            }
            Some(a.len().cmp(&b.len()))
        }
        (
            a @ (Kind::Int(_) | Kind::Float(_) | Kind::Bool(_)),
            b @ (Kind::Int(_) | Kind::Float(_) | Kind::Bool(_)),
        ) => numeric_cmp(a, b),
        _ => return Err(()),
    })
}

fn compare(op: &Comparison, a: &Item, b: &Item) -> std::result::Result<bool, ()> {
    Ok(match op {
        Comparison::Eq => equal(a, b),
        Comparison::NotEq => !equal(a, b),
        Comparison::Is => identical(a, b),
        Comparison::IsNot => !identical(a, b),
        Comparison::Lt => ordered(a, b)?.is_some_and(Ordering::is_lt),
        Comparison::LtE => ordered(a, b)?.is_some_and(Ordering::is_le),
        Comparison::Gt => ordered(a, b)?.is_some_and(Ordering::is_gt),
        Comparison::GtE => ordered(a, b)?.is_some_and(Ordering::is_ge),
        Comparison::In | Comparison::NotIn => {
            let found = match (&a.kind, &b.kind) {
                (Kind::Text(a, _), Kind::Text(b, _)) => b.contains(a),
                (Kind::Text(a, _), Kind::Dict(b)) => b.contains_key(a),
                (_, Kind::List(b) | Kind::Tuple(b)) => b.iter().any(|b| same_element(a, b)),
                _ => return Err(()),
            };
            found != matches!(op, Comparison::NotIn)
        }
    })
}

fn at(index: &str, len: usize) -> Option<usize> {
    let index = index.parse::<isize>().ok()?;
    if index >= 0 {
        Some(index as usize)
    } else {
        len.checked_sub(index.unsigned_abs())
    }
}

fn subscript(object: &Model, key: &Model) -> Eval {
    match (&object.kind, &key.kind) {
        (Kind::Dict(map), Kind::Text(key, _)) => map.get(key).cloned().ok_or(()),
        (Kind::List(list) | Kind::Tuple(list), Kind::Int(key)) => {
            list.get(at(key, list.len()).ok_or(())?).cloned().ok_or(())
        }
        (Kind::Text(text, _), Kind::Int(key)) => {
            let character = text
                .chars()
                .nth(at(key, text.chars().count()).ok_or(())?)
                .ok_or(())?;
            Ok(item(Kind::Text(
                character.to_string(),
                u32::from(character) < 256,
            )))
        }
        _ => Err(()),
    }
}

struct Env<'a> {
    items: &'a [Item],
    object: &'a Item,
    bound: Option<&'a Item>,
}

fn eval(expr: &Expr, env: &Env<'_>) -> Eval {
    let read = |child| eval(child, env);
    let boolean = |value| Ok(item(Kind::Bool(value)));
    match expr {
        Expr::Item { index } => Ok(env.items[*index].clone()),
        Expr::Object => Ok(env.object.clone()),
        Expr::Bound => env.bound.cloned().ok_or(()),
        Expr::Attribute { object, key } => {
            if let Kind::Dict(map) = &read(object)?.kind {
                map.get(key).cloned().ok_or(())
            } else {
                Err(())
            }
        }
        Expr::Subscript { object, key } => subscript(read(object)?.as_ref(), read(key)?.as_ref()),
        Expr::Sequence { tuple, items } => {
            let items = items
                .iter()
                .map(read)
                .collect::<std::result::Result<_, ()>>()?;
            Ok(item(if *tuple {
                Kind::Tuple(items)
            } else {
                Kind::List(items)
            }))
        }
        Expr::Unary { op, value } => {
            let value = read(value)?;
            match (op, &value.kind) {
                (Unary::Not, _) => boolean(!truth(&value)),
                (Unary::UAdd, Kind::Int(_) | Kind::Float(_)) => Ok(value),
                (Unary::USub, Kind::Int(n)) => Ok(item(Kind::Int(if n == "0" {
                    n.clone()
                } else if let Some(n) = n.strip_prefix('-') {
                    n.to_owned()
                } else {
                    format!("-{n}")
                }))),
                (Unary::USub, Kind::Float(n)) => Ok(item(Kind::Float(-n))),
                _ => Err(()),
            }
        }
        Expr::Boolean { stop_on, items } => {
            let (last, rest) = items.split_last().ok_or(())?;
            for child in rest {
                let value = read(child)?;
                if truth(&value) == *stop_on {
                    return Ok(value);
                }
            }
            read(last)
        }
        Expr::Compare { first, rest } => {
            let mut left = read(first)?;
            for (op, child) in rest {
                let right = read(child)?;
                if !compare(op, &left, &right)? {
                    return boolean(false);
                }
                left = right;
            }
            boolean(true)
        }
        Expr::Len { value } => {
            let len = match &read(value)?.kind {
                Kind::Text(text, _) => text.chars().count(),
                Kind::List(list) | Kind::Tuple(list) => list.len(),
                Kind::Dict(map) => map.len(),
                _ => return Err(()),
            };
            Ok(item(Kind::Int(len.to_string())))
        }
        Expr::Any {
            collection,
            predicate,
        } => {
            let collection = read(collection)?;
            let (Kind::List(list) | Kind::Tuple(list)) = &collection.kind else {
                return Err(());
            };
            for value in list {
                if truth(
                    eval(
                        predicate,
                        &Env {
                            bound: Some(value),
                            ..*env
                        },
                    )?
                    .as_ref(),
                ) {
                    return boolean(true);
                }
            }
            boolean(false)
        }
        Expr::Method {
            method,
            receiver,
            args,
        } => {
            let receiver = read(receiver)?;
            match (&receiver.kind, method) {
                (Kind::Dict(map), Method::Get) => {
                    let key = read(&args[0])?;
                    let default = args
                        .get(1)
                        .map(read)
                        .transpose()?
                        .unwrap_or_else(|| item(Kind::None));
                    if let Kind::Text(text, _) = &key.kind {
                        return Ok(map.get(text).cloned().unwrap_or(default));
                    }
                    if hashable(&key) { Ok(default) } else { Err(()) }
                }
                (Kind::Text(text, _), Method::Lower) => {
                    Ok(item(Kind::Text(dataviz_pycompat::py_lower(text), false)))
                }
                (Kind::Text(text, _), Method::Upper) => {
                    Ok(item(Kind::Text(dataviz_pycompat::py_upper(text), false)))
                }
                (Kind::Text(text, _), Method::Strip) => {
                    let trimmed = text.trim_matches(python_whitespace);
                    if trimmed.len() == text.len() {
                        Ok(receiver)
                    } else {
                        Ok(item(Kind::Text(
                            trimmed.to_owned(),
                            trimmed.chars().next().is_some_and(|c| {
                                u32::from(c) < 256 && trimmed.len() == c.len_utf8()
                            }),
                        )))
                    }
                }
                (Kind::Text(text, _), Method::Startswith | Method::Endswith) => {
                    let arg = read(&args[0])?;
                    let matches = |prefix: &Item| match &prefix.kind {
                        Kind::Text(prefix, _) => Ok(if matches!(method, Method::Startswith) {
                            text.starts_with(prefix)
                        } else {
                            text.ends_with(prefix)
                        }),
                        _ => Err(()),
                    };
                    if let Kind::Tuple(items) = &arg.kind {
                        for prefix in items {
                            if matches(prefix)? {
                                return boolean(true);
                            }
                        }
                        boolean(false)
                    } else {
                        boolean(matches(&arg)?)
                    }
                }
                _ => Err(()),
            }
        }
    }
}

fn hashable(value: &Model) -> bool {
    match &value.kind {
        Kind::Dict(_) | Kind::List(_) => false,
        Kind::Tuple(items) => items.iter().all(|value| hashable(value)),
        _ => true,
    }
}

pub fn evaluate(payload: &Value) -> Result<Value> {
    let items = decode_items(decode(payload["items"].clone())?)?;
    let root: usize = decode(payload["model"].clone())?;
    let object = items.get(root).ok_or(INVALID)?;
    check_model(object, &mut (10_000, 2_000_000), 0)?;
    let expr: Expr = decode(payload["expr"].clone())?;
    check_expr(&expr, &items, false, &mut 128)?;
    Ok(json!(
        eval(
            &expr,
            &Env {
                items: &items,
                object,
                bound: None
            }
        )
        .is_ok_and(|item| truth(&item))
    ))
}
