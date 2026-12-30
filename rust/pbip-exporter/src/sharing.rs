use crate::conversions::{
    BLANK_AS_ZERO, NEVER_BLANK, calendar, can_be_blank, is_whole, value_type,
};
use crate::model::Expression;
use serde_json::Value;
use std::collections::HashMap;

pub(crate) const DECLARED: &str = "declared";
pub(crate) const FILTERS: [&str; 4] = [
    "reset_filter",
    "selected_filter",
    "add_filter",
    "replace_filter",
];
const SCOPES: [&str; 11] = [
    "",
    "remove_filter",
    "all_selected",
    "sum_values",
    "avg_values",
    "min_values",
    "max_values",
    "reset_filter",
    "selected_filter",
    "add_filter",
    "replace_filter",
];
const LEAVES: [&str; 5] = [
    "average_rows",
    "year_to_date",
    "prior_in_partition",
    "selected_value",
    "row_value",
];
const WORTH_NAMING: usize = 60;
const MAX_ROUNDS: usize = 64;
const MAX_HINT: usize = 24;

fn new(kind: &str, name: &str, op: &str, children: Vec<Expression>) -> Expression {
    Expression {
        kind: kind.to_owned(),
        value: Value::Null,
        data_type: "unknown".to_owned(),
        name: name.to_owned(),
        entity: String::new(),
        op: op.to_owned(),
        distinct: false,
        children,
    }
}

fn is_same(left: &Expression, right: &Expression) -> bool {
    left.kind == right.kind
        && left.name == right.name
        && (left.op == right.op || left.kind == "measure_ref")
        && left.value == right.value
        && left.entity == right.entity
        && left.distinct == right.distinct
        && left.children.len() == right.children.len()
        && left
            .children
            .iter()
            .zip(&right.children)
            .all(|(left, right)| is_same(left, right))
}

fn is_null(expr: &Expression) -> bool {
    expr.kind == "literal" && expr.value.is_null()
}

fn is_number(expr: &Expression, number: f64) -> bool {
    expr.kind == "literal"
        && matches!(
            expr.data_type.as_str(),
            "unknown" | "" | "integer" | "decimal"
        )
        && expr.value.as_f64() == Some(number)
}

fn has_value(expr: &Expression) -> bool {
    let children = expr.children.as_slice();
    match (expr.kind.as_str(), expr.name.as_str(), expr.op.as_str()) {
        ("literal", _, _) => !expr.value.is_null(),
        ("func", "coalesce", _) | ("binary", BLANK_AS_ZERO, "add" | "sub") => {
            children.iter().any(has_value)
        }
        ("binary", _, "add" | "sub" | "mul") => children.iter().all(has_value),
        ("conditional", _, _) => children.iter().skip(1).all(has_value),
        _ => false,
    }
}

fn zero_filled(expr: &Expression) -> Option<&Expression> {
    match expr.children.as_slice() {
        [value, zero]
            if expr.kind == "func"
                && expr.name == "coalesce"
                && is_number(zero, 0.0)
                && !is_null(value)
                && !matches!(value_type(value), "text" | "truth") =>
        {
            Some(value)
        }
        _ => None,
    }
}

fn blank_as_zero(expr: &Expression, sides: [&Expression; 2]) -> Expression {
    let mut native = new(
        "binary",
        BLANK_AS_ZERO,
        &expr.op,
        sides.map(Clone::clone).to_vec(),
    );
    native.data_type.clone_from(&expr.data_type);
    native
}

fn over_filled(expr: &Expression) -> Option<Expression> {
    let [left, right] = expr.children.as_slice() else {
        return None;
    };
    if expr.kind != "binary" || expr.name == BLANK_AS_ZERO {
        return None;
    }
    let is_plain = |side: &Expression| {
        has_value(side)
            && side.data_type != "string"
            && !matches!(value_type(side), "text" | "truth")
    };
    let sides = match (zero_filled(left), zero_filled(right)) {
        (Some(left), None) if is_plain(right) => [left, right],
        (None, Some(right)) if is_plain(left) => [left, right],
        (Some(left), Some(right))
            if matches!(expr.op.as_str(), "eq" | "ne" | "lt" | "le" | "gt" | "ge") =>
        {
            [left, right]
        }
        _ => return None,
    };
    let is_covered = matches!(
        expr.op.as_str(),
        "add" | "sub" | "eq" | "ne" | "lt" | "le" | "gt" | "ge"
    );
    is_covered.then(|| blank_as_zero(expr, sides))
}

fn tested_blank(test: &Expression) -> Option<&Expression> {
    match test.children.as_slice() {
        [tested, null] if test.kind == "binary" && test.op == "eq" && is_null(null) => Some(tested),
        _ => None,
    }
}

fn both_blank(tested: &Expression, other: &Expression) -> Option<Expression> {
    let ([first, second], [left, right]) = (tested.children.as_slice(), other.children.as_slice())
    else {
        return None;
    };
    let is_sum = other.kind == "binary" && matches!(other.op.as_str(), "add" | "sub");
    if tested.kind != "func" || tested.name != "coalesce" || !is_sum {
        return None;
    }
    let (left, right) = (zero_filled(left)?, zero_filled(right)?);
    (is_same(first, left) && is_same(second, right)).then(|| blank_as_zero(other, [first, second]))
}

fn either_blank(first: &Expression, alone: &Expression, both: &Expression) -> Option<Expression> {
    let [left, right] = both.children.as_slice() else {
        return None;
    };
    let second = zero_filled(right)?;
    if both.kind != "binary" || !is_same(first, left) {
        return None;
    }
    let is_negative = match alone.children.as_slice() {
        [test, null, less] => {
            alone.kind == "conditional"
                && is_null(null)
                && tested_blank(test).is_some_and(|tested| is_same(tested, second))
                && less.kind == "binary"
                && less.op == "sub"
                && matches!(less.children.as_slice(), [zero, value]
                    if is_number(zero, 0.0) && is_same(value, second))
        }
        _ => false,
    };
    let is_found = match both.op.as_str() {
        "sub" => is_negative,
        "add" => is_same(alone, second),
        _ => false,
    };
    is_found.then(|| blank_as_zero(both, [first, second]))
}

fn counts_blank(expr: &Expression) -> Option<Expression> {
    let [test, count, more] = expr.children.as_slice() else {
        return None;
    };
    let ([blanks], [column], [same, one]) = (
        test.children.as_slice(),
        count.children.as_slice(),
        more.children.as_slice(),
    ) else {
        return None;
    };
    let [each, condition] = blanks.children.as_slice() else {
        return None;
    };
    let is_found = test.kind == "func"
        && test.name == "is_blank"
        && blanks.kind == "agg"
        && blanks.name == "sum"
        && is_number(each, 1.0)
        && tested_blank(condition).is_some_and(|tested| is_same(tested, column))
        && count.kind == "agg"
        && count.name == "count_distinct"
        && column.kind == "field_ref"
        && blanks.entity == column.entity
        && more.kind == "binary"
        && more.op == "add"
        && is_same(same, count)
        && is_number(one, 1.0);
    is_found.then(|| {
        let mut every = count.clone();
        "DISTINCTCOUNT".clone_into(&mut every.name);
        every
    })
}

fn shorter(expr: &Expression) -> Option<Expression> {
    let children = expr.children.as_slice();
    match (expr.kind.as_str(), children) {
        ("func", [first, _, ..]) if expr.name == "coalesce" && has_value(first) => {
            Some(first.clone())
        }
        ("conditional", [test, yes, no]) => {
            let tested = tested_blank(test);
            if let Some(tested) = tested {
                if has_value(tested) {
                    return Some(no.clone());
                }
                if yes.kind == "literal" && is_same(tested, no) {
                    return Some(if is_null(yes) {
                        tested.clone()
                    } else {
                        new("func", "coalesce", "", vec![tested.clone(), yes.clone()])
                    });
                }
                if is_null(yes)
                    && let Some(native) = both_blank(tested, no)
                {
                    return Some(native);
                }
                if let Some(native) = either_blank(tested, yes, no) {
                    return Some(native);
                }
            }
            counts_blank(expr)
        }
        ("binary", _) => over_filled(expr),
        _ => None,
    }
}

pub(crate) fn simplified(expr: &Expression) -> Expression {
    let mut out = expr.clone();
    out.children = expr.children.iter().map(simplified).collect();
    while let Some(next) = shorter(&out) {
        out = next;
    }
    out
}

#[derive(Clone, Default)]
struct Place {
    path: Vec<usize>,
    lazy: usize,
    row: Option<usize>,
}

impl Place {
    fn step(&self, index: usize, is_lazy: bool, is_row: bool) -> Self {
        let mut next = self.clone();
        next.path.push(index);
        if is_lazy && next.row.is_none() {
            next.lazy = next.path.len();
        }
        if is_row && next.row.is_none() {
            next.row = Some(self.path.len());
        }
        next
    }
}

struct Facts {
    id: usize,
    cost: usize,
    reads: bool,
    free: bool,
    fixed: bool,
}

type Key = ([String; 6], bool, Vec<usize>);

#[derive(Default)]
struct Survey {
    ids: HashMap<Key, usize>,
    places: Vec<Vec<Place>>,
    costs: Vec<usize>,
}

fn inside(expr: &Expression, place: &Place, index: usize) -> Option<Place> {
    let (is_lazy, is_row) = match (expr.kind.as_str(), expr.name.as_str()) {
        (DECLARED | "unary", _) => (false, false),
        ("func", "coalesce") | ("conditional", _) => (index > 0, false),
        ("binary" | "func", _) => (false, false),
        ("modify", name) if FILTERS.contains(&name) && expr.children.len() == 2 && index == 1 => {
            (false, true)
        }
        _ => return None,
    };
    if calendar(expr).is_some() {
        return None;
    }
    Some(place.step(index, is_lazy, is_row))
}

fn can_be_named(expr: &Expression, facts: &Facts, is_row: bool) -> bool {
    let is_shape = match expr.kind.as_str() {
        "agg" | "lod" | "modify" | "func" | "conditional" => true,
        "binary" => matches!(expr.op.as_str(), "add" | "sub" | "mul" | "div" | "concat"),
        "unary" => expr.op == "neg",
        _ => false,
    };
    is_shape && facts.reads && !facts.fixed && !(is_row && facts.free)
}

impl Survey {
    fn visit(&mut self, expr: &Expression, place: Option<&Place>) -> Facts {
        let kind = expr.kind.as_str();
        let mut facts = Facts {
            id: 0,
            cost: 4 + expr.name.len() + expr.entity.len() + expr.value.as_str().map_or(0, str::len),
            reads: matches!(kind, "agg" | "measure_ref" | "lod")
                || (kind == "modify" && expr.name != "row_value"),
            free: kind == "field_ref",
            fixed: matches!(
                kind,
                "window" | "opaque" | "set_membership" | "lookup_map" | DECLARED
            ) || (kind == "modify"
                && !SCOPES.contains(&expr.name.as_str())
                && !LEAVES.contains(&expr.name.as_str())),
        };
        let is_boundary = matches!(kind, "agg" | "lod" | "modify");
        let mut ids = Vec::with_capacity(expr.children.len());
        for (index, child) in expr.children.iter().enumerate() {
            let next = place.and_then(|place| inside(expr, place, index));
            let found = self.visit(child, next.as_ref());
            ids.push(found.id);
            facts.cost += found.cost;
            facts.reads |= found.reads;
            facts.free |= found.free;
            facts.fixed |= found.fixed && !is_boundary;
        }
        facts.free &= !is_boundary;
        let op = if matches!(kind, "measure_ref" | "bound") {
            ""
        } else {
            &expr.op
        };
        let texts = [kind, op, &expr.name, &expr.entity, &expr.data_type].map(str::to_owned);
        let [kind, op, name, entity, data_type] = texts;
        let written = [kind, op, name, entity, data_type, expr.value.to_string()];
        let count = self.ids.len();
        facts.id = *self
            .ids
            .entry((written, expr.distinct, ids))
            .or_insert(count);
        if facts.id == count {
            self.places.push(Vec::new());
            self.costs.push(facts.cost);
        }
        if let Some(place) = place
            && can_be_named(expr, &facts, place.row.is_some())
        {
            self.places[facts.id].push(place.clone());
        }
        facts
    }

    fn best(self) -> Option<(Vec<Place>, usize)> {
        let mut best: Option<(usize, Vec<Place>, usize)> = None;
        for (places, cost) in self.places.into_iter().zip(self.costs) {
            if places.len() < 2 || cost * (places.len() - 1) < WORTH_NAMING {
                continue;
            }
            let shared = common(&places);
            let is_certain = places.iter().any(|place| place.lazy <= shared);
            if is_certain && best.as_ref().is_none_or(|(known, _, _)| cost > *known) {
                best = Some((cost, places, shared));
            }
        }
        best.map(|(_, places, shared)| (places, shared))
    }
}

fn common(places: &[Place]) -> usize {
    let first = &places[0];
    let mut shared = first.path.len();
    for place in places {
        shared = shared.min(
            first
                .path
                .iter()
                .zip(&place.path)
                .take_while(|(one, other)| one == other)
                .count(),
        );
    }
    places
        .iter()
        .filter_map(|place| place.row)
        .fold(shared, usize::min)
}

fn at<'a>(expr: &'a mut Expression, path: &[usize]) -> &'a mut Expression {
    path.iter()
        .fold(expr, |node, index| &mut node.children[*index])
}

fn hint(expr: &Expression) -> String {
    let named = match expr.kind.as_str() {
        "measure_ref" => expr.name.clone(),
        "agg" if expr.children[0].kind == "field_ref" => {
            format!("{} {}", expr.name, expr.children[0].name)
        }
        "modify" if matches!(expr.name.as_str(), "selected_value" | "row_value") => {
            expr.children[0].name.clone()
        }
        _ => {
            let skipped = usize::from(expr.kind == "conditional");
            let (tests, results) = expr.children.split_at(skipped.min(expr.children.len()));
            return results
                .iter()
                .chain(tests)
                .map(hint)
                .find(|found| !found.is_empty())
                .unwrap_or_default();
        }
    };
    let mut written = String::new();
    for byte in named.bytes() {
        if written.len() >= MAX_HINT {
            break;
        }
        if byte.is_ascii_alphanumeric() {
            written.push(char::from(byte.to_ascii_lowercase()));
        } else if !written.is_empty() && !written.ends_with('_') {
            written.push('_');
        }
    }
    written.trim_end_matches('_').to_owned()
}

fn reference(expr: &Expression, name: &str) -> Expression {
    let is_open = can_be_blank(expr);
    let mut found = new(
        "bound",
        name,
        if is_open { "" } else { NEVER_BLANK },
        vec![],
    );
    found.data_type = match value_type(expr) {
        "text" => "string",
        "number" if is_whole(expr) => "integer",
        "number" => "decimal",
        "truth" => "boolean",
        "date" => "date",
        "moment" => "datetime",
        _ => "unknown",
    }
    .to_owned();
    found
}

fn name_once(root: &mut Expression, places: &[Place], shared: usize, serial: usize) {
    let first = at(root, &places[0].path).clone();
    let hint = hint(&first);
    let hint = if hint.is_empty() { "value" } else { &hint };
    let name = format!("__{hint}_{serial}");
    for place in places {
        let found = at(root, &place.path);
        *found = reference(found, &name);
    }
    let above = &places[0].path[..shared];
    if at(root, above).kind != DECLARED
        && let Some((index, parent)) = above.split_last()
        && at(root, parent).kind == DECLARED
    {
        declare(at(root, parent), *index, name, first);
        return;
    }
    let holder = at(root, above);
    if holder.kind != DECLARED {
        let body = std::mem::replace(holder, new(DECLARED, "", "", vec![]));
        holder.value = Value::Array(Vec::new());
        holder.children = vec![body];
        declare(holder, 0, name, first);
        return;
    }
    let index = places.iter().map(|place| place.path[shared]).min();
    declare(holder, index.unwrap_or_default(), name, first);
}

fn declare(holder: &mut Expression, index: usize, name: String, value: Expression) {
    if let Value::Array(names) = &mut holder.value {
        names.insert(index, Value::String(name));
    }
    holder.children.insert(index, value);
}

fn share_within(expr: &mut Expression, serial: &mut usize) {
    for _ in 0..MAX_ROUNDS {
        let mut survey = Survey::default();
        survey.visit(expr, Some(&Place::default()));
        let Some((places, shared)) = survey.best() else {
            break;
        };
        *serial += 1;
        name_once(expr, &places, shared, *serial);
    }
    share_scopes(expr, serial);
}

fn share_scopes(expr: &mut Expression, serial: &mut usize) {
    let is_scope =
        expr.kind == "lod" || (expr.kind == "modify" && SCOPES.contains(&expr.name.as_str()));
    for (index, child) in expr.children.iter_mut().enumerate() {
        if is_scope && index == 0 {
            share_within(child, serial);
        } else if expr.kind != "agg" && expr.kind != "window" {
            share_scopes(child, serial);
        }
    }
}

pub(crate) fn shared(mut expr: Expression) -> Expression {
    share_within(&mut expr, &mut 0);
    expr
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::hash::{DefaultHasher, Hash, Hasher};

    fn literal(value: Value) -> Expression {
        let mut out = new("literal", "", "", vec![]);
        out.value = value;
        out
    }

    fn call(name: &str, children: Vec<Expression>) -> Expression {
        new("func", name, "", children)
    }

    fn joined(op: &str, left: Expression, right: Expression) -> Expression {
        new("binary", "", op, vec![left, right])
    }

    fn field(name: &str) -> Expression {
        let mut out = new("field_ref", name, "", vec![]);
        out.entity = "Sales".into();
        out
    }

    fn agg(name: &str, column: &str) -> Expression {
        let mut out = new("agg", name, "", vec![field(column)]);
        out.entity = "Sales".into();
        out
    }

    fn scoped(name: &str, body: Expression, test: Expression) -> Expression {
        let mut out = new("modify", name, "", vec![body, test]);
        out.entity = "Sales".into();
        out
    }

    fn filled(value: Expression) -> Expression {
        call("coalesce", vec![value, literal(json!(0))])
    }

    fn guarded(value: Expression) -> Expression {
        let test = joined("eq", value.clone(), literal(Value::Null));
        new("conditional", "", "", vec![test, literal(json!(0)), value])
    }

    fn native(op: &str, left: Expression, right: Expression) -> Expression {
        let both = call("coalesce", vec![left.clone(), right.clone()]);
        let test = joined("eq", both, literal(Value::Null));
        let sum = joined(op, filled(left), filled(right));
        new("conditional", "", "", vec![test, literal(Value::Null), sum])
    }

    fn split(op: &str, left: Expression, right: Expression) -> Expression {
        let is_blank = |value: &Expression| joined("eq", value.clone(), literal(Value::Null));
        let alone = if op == "sub" {
            joined("sub", literal(json!(0)), right.clone())
        } else {
            right.clone()
        };
        let parts = vec![is_blank(&right), literal(Value::Null), alone];
        let missing = new("conditional", "", "", parts);
        let both = joined(op, left.clone(), guarded(right));
        new("conditional", "", "", vec![is_blank(&left), missing, both])
    }

    #[derive(Clone, Default)]
    struct World {
        seed: u64,
        filters: u64,
        row: Option<u64>,
        names: HashMap<String, Option<f64>>,
        reads: std::rc::Rc<std::cell::Cell<usize>>,
    }

    fn picked(parts: impl Hash) -> Option<f64> {
        let mut hasher = DefaultHasher::new();
        parts.hash(&mut hasher);
        [None, Some(0.0), Some(1.0), Some(2.0), Some(-1.0)][(hasher.finish() % 5) as usize]
    }

    fn value(expr: &Expression, world: &World) -> Option<f64> {
        let get = |index: usize| value(&expr.children[index], world);
        let truth = |test: bool| Some(f64::from(u8::from(test)));
        match expr.kind.as_str() {
            "literal" => expr.value.as_f64(),
            "bound" => world.names[&expr.name],
            "field_ref" => picked((world.seed, &expr.name, world.row.expect("a row"))),
            "measure_ref" | "agg" => {
                assert!(
                    expr.kind == "agg" || world.row.is_none(),
                    "a measure inside a row changes its filters"
                );
                world.reads.set(world.reads.get() + 1);
                let column = expr.children.first().map(|column| &column.name);
                picked((world.seed, &expr.name, column, world.filters))
            }
            "unary" => truth(get(0) != Some(1.0)),
            "conditional" => get(if get(0) == Some(1.0) { 1 } else { 2 }),
            "func" => (0..expr.children.len()).find_map(get),
            DECLARED => {
                let mut world = world.clone();
                let names = expr.value.as_array().expect("names");
                let (body, values) = expr.children.split_last().expect("a body");
                for (name, given) in names.iter().zip(values) {
                    let name = name.as_str().expect("a name").to_owned();
                    let given = value(given, &world);
                    assert!(world.names.insert(name, given).is_none());
                }
                value(body, &world)
            }
            "modify" => {
                let mut settled = world.clone();
                let kept: Vec<_> = (0..4)
                    .map(|row| {
                        settled.row = Some(row);
                        row_test(&expr.children[1], &settled, world)
                    })
                    .map(|found| found.map(f64::to_bits))
                    .collect();
                let mut hasher = DefaultHasher::new();
                (&expr.name, world.filters, kept).hash(&mut hasher);
                let mut inner = world.clone();
                inner.filters = hasher.finish();
                inner.row = None;
                value(&expr.children[0], &inner)
            }
            "binary" => {
                let (left, right) = (get(0), get(1));
                let is_native = expr.name == BLANK_AS_ZERO;
                let zero = |side: Option<f64>| side.unwrap_or(0.0);
                match expr.op.as_str() {
                    "and" => truth(left == Some(1.0) && right == Some(1.0)),
                    "eq" if is_native => truth(zero(left) == zero(right)),
                    "eq" => truth(left == right),
                    "lt" if is_native => truth(zero(left) < zero(right)),
                    "lt" => Some(f64::from(u8::from(left? < right?))),
                    "div" => Some(left? / right.filter(|by| *by != 0.0)?),
                    op => {
                        if is_native && left.is_none() && right.is_none() {
                            return None;
                        }
                        let (left, right) = if is_native {
                            (zero(left), zero(right))
                        } else {
                            (left?, right?)
                        };
                        Some(if op == "add" {
                            left + right
                        } else {
                            left - right
                        })
                    }
                }
            }
            other => panic!("{other}"),
        }
    }

    fn row_test(test: &Expression, rows: &World, outer: &World) -> Option<f64> {
        let mut settled = test.clone();
        let mut names = rows.clone();
        fn settle(expr: &mut Expression, outer: &World, names: &mut World) {
            if matches!(expr.kind.as_str(), "modify" | "measure_ref") {
                let name = format!("settled{}", names.names.len());
                names.names.insert(name.clone(), value(expr, outer));
                *expr = new("bound", &name, "", vec![]);
            } else {
                for child in &mut expr.children {
                    settle(child, outer, names);
                }
            }
        }
        settle(&mut settled, outer, &mut names);
        value(&settled, &names)
    }

    fn formulas() -> Vec<Expression> {
        let total = || new("measure_ref", "Total sales", "", vec![]);
        let year = || filled(field("Year"));
        let last = || agg("max", "Year");
        let month = || {
            let test = joined("eq", year(), filled(last()));
            scoped("add_filter", agg("max", "Month number"), test)
        };
        let is_first = || joined("eq", month(), literal(json!(1)));
        let before = || {
            let earlier = joined("sub", guarded(last()), literal(json!(1)));
            new("conditional", "", "", vec![is_first(), earlier, last()])
        };
        let this = || {
            let test = joined(
                "and",
                joined("eq", year(), filled(last())),
                joined("eq", filled(field("Month number")), filled(month())),
            );
            scoped("reset_filter", total(), test)
        };
        let earlier = || {
            let test = joined(
                "and",
                joined("eq", year(), filled(before())),
                joined("lt", filled(field("Month number")), filled(month())),
            );
            scoped("reset_filter", total(), test)
        };
        let nothing = || literal(Value::Null);
        let is_blank = |value: Expression| joined("eq", value, nothing());
        let plus = |value: Expression| joined("add", guarded(value), literal(json!(0)));
        let change = native("sub", plus(this()), plus(earlier()));
        let plain = native("sub", this(), earlier());
        vec![
            joined("div", change.clone(), plus(earlier())),
            joined("div", plain.clone(), earlier()),
            joined("div", split("sub", this(), earlier()), earlier()),
            joined("div", split("add", this(), earlier()), earlier()),
            new(
                "conditional",
                "",
                "",
                vec![
                    is_blank(earlier()),
                    nothing(),
                    joined("div", plain, earlier()),
                ],
            ),
            new(
                "conditional",
                "",
                "",
                vec![is_first(), this(), joined("add", this(), earlier())],
            ),
            joined("add", filled(this()), earlier()),
            joined("lt", filled(this()), filled(earlier())),
            scoped(
                "replace_filter",
                joined("div", change, this()),
                joined("eq", year(), filled(before())),
            ),
            call(
                "coalesce",
                vec![this(), earlier(), joined("add", this(), earlier())],
            ),
        ]
    }

    #[test]
    fn repeated_parts_are_calculated_once_with_the_same_result() {
        for formula in formulas() {
            let short = simplified(&formula);
            let once = shared(short.clone());
            let (mut before, mut after) = (0, 0);
            for seed in 0..400 {
                let read = |expr: &Expression| {
                    let world = World {
                        seed,
                        ..World::default()
                    };
                    (value(expr, &world), world.reads.get())
                };
                let (expected, reads) = read(&formula);
                assert_eq!(read(&short).0, expected, "{formula:?}");
                let (found, fewer) = read(&once);
                assert_eq!(found, expected, "{once:?}");
                before += reads;
                after += fewer;
            }
            assert!(after < before, "{after} {before} {once:?}");
        }
    }

    #[test]
    fn a_blank_and_a_distinct_list_keep_their_own_meaning() {
        let empty = joined("eq", filled(literal(Value::Null)), literal(json!(0)));
        let rows = |distinct| {
            let mut table = new("modify", "table_values", "", vec![field("Year")]);
            table.distinct = distinct;
            new("modify", "sum_values", "", vec![literal(json!(1)), table])
        };
        let test = joined("eq", rows(false), literal(Value::Null));
        let counted = vec![test, literal(json!(0)), rows(true)];
        for formula in [empty, new("conditional", "", "", counted)] {
            assert_eq!(simplified(&formula), formula);
        }
    }

    #[test]
    fn a_part_is_not_moved_out_of_the_filters_or_the_branch_that_need_it() {
        let long = || {
            agg(
                "sum",
                "A column with quite a long name, longer than most of them",
            )
        };
        let test = || joined("eq", field("Year"), literal(json!(1)));
        let one = || literal(json!(1));
        let either = vec![test_of(), long(), joined("add", long(), one())];
        let apart = joined("add", long(), scoped("add_filter", long(), test()));
        for formula in [apart, new("conditional", "", "", either)] {
            assert_eq!(shared(formula.clone()), formula);
        }
        let together = joined("mul", long(), joined("add", long(), one()));
        assert_eq!(shared(together).kind, DECLARED);
        fn test_of() -> Expression {
            joined("eq", agg("max", "Year"), literal(json!(1)))
        }
    }
}
