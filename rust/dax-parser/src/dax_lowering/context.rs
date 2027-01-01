use super::filters::{
    CHAINED, CROSSED, FRAMED, LINKED, NONBLANK, RANKED, among, calculate, captured, captures,
    carried, child, closed, columns, counted, counted_through, enclosed, entity_rows, every_row,
    filtered, framed_name, grouped, is_rows, iterated, kept, looked_up, nonblank_value, present_in,
    pure, reads_related, rebased, row_columns, row_predicate, rows_of, top_value, with_row_values,
};
use super::functions::{
    advanced, boundary, coalesced, elapsed, extreme, func, joined, opening, period, piece,
    scalar as scalar_function, separated, shifted, solid, statistic, timed, unavailable, when,
    whole_literal, zero_of,
};
use super::*;
use std::collections::HashSet;

pub(super) const PROTOCOL: &str = "dataviz.dax_context.v1";
const MAX_VARIABLES: usize = 32;
const MAX_LISTED: usize = 512;
const FIELDS: usize = 65_536;
const SEPARATED: [(char, &str); 3] = [
    (
        '.',
        "ca ca-es da da-dk de de-be de-de de-it de-lu el el-cy el-gr es es-ar es-bo es-cl es-co es-ec es-es es-py es-uy es-ve eu eu-es gl gl-es hr hr-hr id id-id it it-it nl nl-be nl-nl pt pt-br ro ro-ro sl sl-si tr tr-tr vi vi-vn",
    ),
    (
        '\u{a0}',
        "bg bg-bg cs cs-cz de-at es-cr et et-ee fi fi-fi fr-ca hu hu-hu lt lt-lt lv lv-lv nb nb-no nn nn-no pl pl-pl pt-pt ru ru-ru sk sk-sk sv sv-se uk uk-ua",
    ),
    ('\u{202f}', "fr fr-fr"),
];
pub(super) const OUTER: &str = "outer_value";
pub(super) const RELATED: &str = "related";
pub(super) const OVER_VALUES: &str = "FILTER VALUES";
pub(super) const EVERY: &str = "EVERY ";
pub(super) const AMONG: &str = "among_values";
const MAX_ROWS: usize = 64;
const MAX_ADDED: usize = 8;
const DATE_TABLES: &str = "localdatetable_";
const FAILURE: &str = "failure";
const SCALARS: [&str; 25] = [
    "IF",
    "SWITCH",
    "DIVIDE",
    "COALESCE",
    "FORMAT",
    "ISBLANK",
    "CONCATENATE",
    "COMBINEVALUES",
    "INT",
    "ROUND",
    "ABS",
    "YEAR",
    "QUARTER",
    "MONTH",
    "DAY",
    "WEEKDAY",
    "WEEKNUM",
    "EOMONTH",
    "EDATE",
    "DATEDIFF",
    "UPPER",
    "LOWER",
    "LEFT",
    "RIGHT",
    "MID",
];
const TABLES: [&str; 17] = [
    FRAMED,
    RANKED,
    CHAINED,
    NONBLANK,
    "table",
    "filtered_table",
    "filtered_values",
    "values",
    "replacing",
    "cleared",
    "restored",
    "reset_rows",
    "selected_rows",
    "ALL",
    "ALLSELECTED",
    "constructed",
    "summarized",
];

pub(super) struct Row {
    keys: Vec<Value>,
    added: Vec<(String, Node)>,
}

type Listed = (Node, Node, Vec<Node>);

#[derive(Clone)]
pub(super) struct Scope<'a> {
    pub(super) row: Option<String>,
    pub(super) entity: &'a str,
    tables: &'a HashMap<String, String>,
    variables: HashMap<String, (Node, usize)>,
    shifted: usize,
    filtering: bool,
    frames: Vec<Vec<Value>>,
    barrier: usize,
}

impl Scope<'_> {
    pub(super) fn binds(&self, key: &str) -> bool {
        self.variables.contains_key(key)
    }

    fn row_columns(&self) -> impl DoubleEndedIterator<Item = &Value> {
        self.frames[self.barrier..].iter().flatten()
    }

    pub(super) fn row_key(&self, context: &Context, key: &str) -> Option<&Value> {
        self.row_columns().rev().find(|column| {
            column["name"]
                .as_str()
                .is_some_and(|name| context.fold(name) == key)
        })
    }
}

fn only_value(field: &Node) -> Lowered<Node> {
    let several = binary("gt", distinct_values(field.clone())?, one()?)?;
    let value = modified("selected_value", "", vec![field.clone(), blank()?])?;
    when(several, unavailable()?, value)
}

fn emptied(branches: &mut [Node]) -> Lowered<()> {
    let number = |node: &Node| {
        matches!(
            scalar_type(&node.value),
            Some(ScalarType::Number | ScalarType::Integer)
        )
    };
    let empty = |node: &Node| is_literal(node) && node.value["value"] == "";
    if branches.iter().any(number) && branches.iter().all(|node| number(node) || empty(node)) {
        for branch in branches {
            if empty(branch) {
                *branch = blank()?;
            }
        }
    }
    Ok(())
}

fn known_single(branch: &Node, test: &Node) -> Lowered<Node> {
    fn mapped(value: &Value, guard: &Value, shown: &Value) -> Value {
        if value == guard {
            return shown.clone();
        }
        let mut value = value.clone();
        if let Some(inner) = value["children"].as_array_mut() {
            for child in inner {
                *child = mapped(child, guard, shown);
            }
        }
        value
    }
    if test.value["op"] == "and" {
        let first = known_single(branch, &child(&test.value, 0)?)?;
        return known_single(&first, &child(&test.value, 1)?);
    }
    let [count, single] = children(&test.value) else {
        return Ok(branch.clone());
    };
    let field = children(count)
        .get(1)
        .and_then(|count| children(count).first());
    let Some(field) = field.filter(|field| kind(field) == "field_ref" && single["value"] == 1)
    else {
        return Ok(branch.clone());
    };
    let field = node_from_value(field.clone())?;
    if test.value != binary("eq", distinct_values(field.clone())?, one()?)?.value {
        return Ok(branch.clone());
    }
    let guard = only_value(&field)?.value;
    let shown = child(&guard, 2)?.value;
    let mut result = node_from_value(mapped(&branch.value, &guard, &shown))?;
    result.class = branch.class;
    Ok(result)
}

pub(super) fn scalared(value: Node) -> Lowered<Node> {
    match kind(&value.value) {
        "values" => only_value(&child(&value.value, 0)?),
        NONBLANK => nonblank_value(&value.value),
        "modify" if value.value["name"] == "top_values" => top_value(value),
        _ => Ok(value),
    }
}

pub(super) fn omitted() -> Lowered<Node> {
    named("omitted", "", Vec::new())
}

pub(super) fn is_true(node: &Node) -> bool {
    is_literal(node) && node.value["value"] == true
}

fn is_column_text(name: &str) -> bool {
    !name.is_empty() && !name.contains(']')
}

fn column_names(table: &Value) -> &[Value] {
    table["value"].as_array().map_or(&[], Vec::as_slice)
}

pub(super) fn listing(name: &str, names: Vec<Value>, parts: Vec<Node>) -> Lowered<Node> {
    node(name, Value::Array(names), "unknown", "", "", "", parts)
}

fn row_tests(table: &Value) -> Lowered<Vec<Node>> {
    children(table).iter().map(|row| child(row, 0)).collect()
}

fn retested(table: &Value, tests: Vec<Node>, passing: Vec<Node>) -> Lowered<Node> {
    let mut rows = Vec::new();
    for ((row, test), passes) in children(table).iter().zip(tests).zip(passing) {
        let mut cells = vec![and_filter(test, passes)?];
        for cell in &children(row)[1..] {
            cells.push(node_from_value(cell.clone())?);
        }
        rows.push(named("row", "", cells)?);
    }
    listing("constructed", column_names(table).to_vec(), rows)
}

fn falling(unit: Option<&Node>, fallback: bool) -> Lowered<bool> {
    match unit.map(|unit| unit.value["name"].as_str()) {
        None => Ok(fallback),
        Some(Some("DESC" | "FALSE" | "0")) => Ok(true),
        Some(Some("ASC" | "TRUE" | "1")) => Ok(false),
        _ => Err(Fail::Unsupported),
    }
}

fn ranked(rows: Vec<Listed>, descending: bool) -> Lowered<Vec<Listed>> {
    let mut given = Vec::with_capacity(rows.len());
    for (test, text, mut keys) in rows {
        let key = keys.pop().ok_or(Fail::Unsupported)?;
        given.push((key, (test, text, keys)));
    }
    if given.iter().all(|(key, _)| whole_literal(key).is_some()) {
        given.sort_by_key(|(key, _)| {
            let place = whole_literal(key).map(i128::from);
            place.map(|place| if descending { -place } else { place })
        });
        return Ok(given.into_iter().map(|(_, row)| row).collect());
    }
    if !given.iter().all(|(key, _)| is_predicate(key)) {
        return Err(Fail::Unsupported);
    }
    let mut sorted = Vec::with_capacity(given.len() * 2);
    for passing in [descending, !descending] {
        for (key, (test, text, keys)) in &given {
            let key = coalesced(key.clone(), literal(json!(false), "boolean")?)?;
            let key = if passing { key } else { not(key)? };
            let test = and_filter(test.clone(), key)?;
            sorted.push((test, text.clone(), keys.clone()));
        }
    }
    Ok(sorted)
}

fn is_table(value: &Value) -> bool {
    TABLES.contains(&kind(value)) || is_rows(value)
}

fn one_column(table: &Value) -> bool {
    matches!(
        kind(table),
        "values" | "filtered_values" | "cleared" | "restored"
    ) && row_columns(table).len() == 1
}

fn sorting(function: &str, position: usize) -> bool {
    match function.trim_start_matches(EVERY) {
        "RANKX" => position > 2,
        "CONCATENATEX" => position > 3 && position.is_multiple_of(2),
        "TOPN" => position > 2 && !position.is_multiple_of(2),
        "ISONORAFTER" => position % 3 == 2,
        _ => false,
    }
}

pub(super) fn children(value: &Value) -> &[Value] {
    value["children"].as_array().map_or(&[], Vec::as_slice)
}

pub(super) fn is_field(node: &Node) -> bool {
    kind(&node.value) == "field_ref"
}

pub(super) fn is_literal(node: &Node) -> bool {
    kind(&node.value) == "literal"
}

pub(super) fn named(kind: &str, name: &str, args: Vec<Node>) -> Lowered<Node> {
    node(kind, Value::Null, "unknown", name, "", "", args)
}

pub(super) fn one() -> Lowered<Node> {
    literal(json!(1), "integer")
}

pub(super) fn true_node() -> Lowered<Node> {
    literal(json!(true), "boolean")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScalarType {
    Number,
    Integer,
    Text,
    Boolean,
    Date,
    Blank,
    Unknown,
}

fn declared_type(data_type: &Value) -> ScalarType {
    match data_type.as_str() {
        Some("string") => ScalarType::Text,
        Some("integer") => ScalarType::Integer,
        Some("decimal") => ScalarType::Number,
        Some("boolean") => ScalarType::Boolean,
        Some("date" | "datetime" | "timestamp") => ScalarType::Date,
        _ => ScalarType::Unknown,
    }
}

fn summed_type(args: &[Value]) -> ScalarType {
    let whole = args.iter().all(|arg| {
        matches!(
            scalar_type(arg),
            Some(ScalarType::Integer | ScalarType::Blank)
        )
    });
    if whole {
        ScalarType::Integer
    } else {
        ScalarType::Number
    }
}

fn shared_type(args: &[Value]) -> Option<ScalarType> {
    args.iter().try_fold(ScalarType::Blank, |found, arg| {
        common_type(found, scalar_type(arg)?)
    })
}

pub(super) fn scalar_type(value: &Value) -> Option<ScalarType> {
    use ScalarType::{Blank, Boolean, Date, Integer, Number, Text, Unknown};
    let args = children(value);
    Some(match kind(value) {
        "literal" if value["value"].is_null() => Blank,
        "literal" | "field_ref" | "measure_ref" => declared_type(&value["data_type"]),
        "captured" => return scalar_type(args.first()?),
        "agg" => match value["name"].as_str()? {
            "min" | "max" => return scalar_type(args.first()?),
            "count" | "count_distinct" => Integer,
            "sum" => summed_type(args.get(..1)?),
            _ => Number,
        },
        "binary" => match value["op"].as_str()? {
            "concat" => Text,
            "add" | "sub" | "mul" | "mod" => summed_type(args),
            "div" => Number,
            _ => Boolean,
        },
        "unary" if value["op"] == "not" => Boolean,
        "unary" => summed_type(args),
        "func" => match value["name"].as_str()? {
            "substring" | "regexp_replace" | "to_string" | "upper" | "lower" | "repeat" => Text,
            "date_span" | "steady" => Number,
            "position" => Integer,
            "round" | "power" | "sqrt" | "exp" | "ln" | "log10" => Number,
            "to_integer" | "length" | "year" | "quarter" | "month" | "day" | "hour" | "minute"
            | "second" | "date_diff" => Integer,
            "date_trunc" | "date_add" | "today" | "now" => Date,
            "is_blank" => Boolean,
            "coalesce" => return shared_type(args),
            _ => return None,
        },
        "modify" => match value["name"].as_str()? {
            "in_scope" | "is_filtered" | "is_cross_filtered" | AMONG => Boolean,
            "multiple_round" | "average_rows" | "avg_values" => Number,
            "total" | "largest" | "smallest" => summed_type(args),
            "mean" => Number,
            "rank_values" | "rank_listed" => Integer,
            "join_values" | "fixed_text" => Text,
            "unavailable" => Blank,
            "min_values" | "max_values" if matches!(scalar_type(args.first()?)?, Date | Text) => {
                return scalar_type(args.first()?);
            }
            "sum_values" | "min_values" | "max_values" => summed_type(args.get(..1)?),
            "selected_value" => shared_type(args).unwrap_or(Unknown),
            "replace_filter" | "add_filter" | "remove_filter" | "reset_filter"
            | "selected_filter" | "restore_filter" | "year_to_date" | "all_selected"
            | "prior_in_partition" | "use_relationship" | "row_value" | "outer_context" | OUTER => {
                return scalar_type(args.first()?);
            }
            _ => return None,
        },
        "conditional" => return shared_type(args.get(1..)?),
        _ => return None,
    })
}

fn common_type(left: ScalarType, right: ScalarType) -> Option<ScalarType> {
    use ScalarType::{Blank, Integer, Number, Unknown};
    match (left, right) {
        (Blank, other) | (other, Blank) => Some(other),
        (Unknown, _) | (_, Unknown) => Some(Unknown),
        (Integer, Number) | (Number, Integer) => Some(Number),
        (left, right) => (left == right).then_some(left),
    }
}

pub(super) fn compared_type(left: &Node, right: &Node) -> Option<ScalarType> {
    use ScalarType::{Blank, Number, Unknown};
    match (scalar_type(&left.value)?, scalar_type(&right.value)?) {
        (Unknown, Blank) if kind(&left.value) == "measure_ref" => Some(Number),
        (Unknown, other) | (other, Unknown) => Some(other),
        (left, right) => common_type(left, right),
    }
}

pub(super) fn numeric(node: &Node) -> bool {
    use ScalarType::{Blank, Integer, Number, Unknown};
    matches!(
        scalar_type(&node.value),
        Some(Number | Integer | Blank | Unknown)
    )
}

pub(super) fn is_predicate(node: &Node) -> bool {
    scalar_type(&node.value) == Some(ScalarType::Boolean)
}

pub(super) fn supported_scope(value: &Value, row_entity: Option<&str>) -> bool {
    match kind(value) {
        "field_ref" => {
            row_entity.is_some()
                && (value["entity"].as_str() == row_entity || value["op"] == RELATED)
        }
        "agg" => true,
        "modify" if value["name"] == OUTER => row_entity.is_some(),
        "modify" if value["name"] == "selected_value" => true,
        "modify" if value["name"] == AMONG => supported_scope(&children(value)[0], row_entity),
        "modify" | "measure_ref" | "captured" => row_entity.is_none(),
        _ => children(value)
            .iter()
            .all(|child| supported_scope(child, row_entity)),
    }
}

pub(super) fn measure(node: &Node) -> bool {
    scalar_type(&node.value).is_some() && supported_scope(&node.value, None)
}

pub(super) fn calculated(value: &Value) -> bool {
    matches!(kind(value), "agg" | "modify" | "measure_ref" | "captured")
        || children(value).iter().any(calculated)
}

pub(super) fn unwrap_outer(value: &Value) -> Value {
    if kind(value) == "modify" && value["name"] == OUTER {
        return children(value)[0].clone();
    }
    let mut result = value.clone();
    result["children"] = children(value).iter().map(unwrap_outer).collect();
    result
}

pub(super) fn outer_free_fields<'a>(value: &'a Value, found: &mut Vec<&'a Value>) {
    if kind(value) == "modify" && value["name"] == AMONG {
        return outer_free_fields(&children(value)[0], found);
    }
    if matches!(kind(value), "agg" | "modify" | "measure_ref") {
        return;
    }
    if kind(value) == "field_ref" && !found.contains(&value) {
        found.push(value);
    }
    for child in children(value) {
        outer_free_fields(child, found);
    }
}

fn reads_measure(value: &Value) -> bool {
    match kind(value) {
        "measure_ref" => true,
        "modify" | "agg" => false,
        _ => children(value).iter().any(reads_measure),
    }
}

pub(super) fn shaped(name: &str, entity: &str, shape: &str, args: Vec<Node>) -> Lowered<Node> {
    Ok(nullable(node(
        "modify",
        Value::Null,
        "unknown",
        name,
        entity,
        shape,
        args,
    )?))
}

pub(super) fn modified(name: &str, entity: &str, args: Vec<Node>) -> Lowered<Node> {
    shaped(name, entity, "", args)
}

pub(super) fn balanced(op: &str, mut parts: Vec<Node>) -> Lowered<Node> {
    while parts.len() > 1 {
        let mut next = Vec::with_capacity(parts.len().div_ceil(2));
        let mut pending = parts.into_iter();
        while let Some(left) = pending.next() {
            next.push(match pending.next() {
                Some(right) => binary(op, left, right)?,
                None => left,
            });
        }
        parts = next;
    }
    parts.pop().ok_or(Fail::Unsupported)
}

fn not(inner: Node) -> Lowered<Node> {
    if !is_predicate(&inner) {
        return Err(Fail::Unsupported);
    }
    node("unary", Value::Null, "unknown", "", "", "not", vec![inner])
}

fn owner(field: &Node) -> Lowered<String> {
    let entity = field.value["entity"].as_str().ok_or(Fail::Unsupported)?;
    Ok(entity.to_owned())
}

pub(super) fn distinct_values(field: Node) -> Lowered<Node> {
    let entity = owner(&field)?;
    let missing = binary("eq", field.clone(), blank()?)?;
    let blanks = aggregate("sum", &entity, vec![one()?, missing])?;
    let present = aggregate("count_distinct", &entity, vec![field])?;
    let extra = binary("add", present.clone(), one()?)?;
    Ok(nullable(named(
        "conditional",
        "",
        vec![named("func", "is_blank", vec![blanks])?, present, extra],
    )?))
}

pub(super) fn nullable(mut node: Node) -> Node {
    node.class = Class::Nullable;
    node
}

pub(super) fn negative(operand: Node) -> Lowered<Node> {
    if let Value::Number(number) = &operand.value["value"]
        && is_literal(&operand)
    {
        let whole = operand.value["data_type"] == "integer";
        return match (whole, number.as_i64(), number.as_f64()) {
            (true, Some(number), _) => literal(json!(-number), "integer"),
            (false, _, Some(number)) => literal(json!(-number), "decimal"),
            _ => Err(Fail::Unsupported),
        };
    }
    if !numeric(&operand) {
        return Err(Fail::Unsupported);
    }
    node(
        "unary",
        Value::Null,
        "unknown",
        "",
        "",
        "neg",
        vec![operand],
    )
}

impl Parser<'_> {
    pub(super) fn scalar_place(&self, start: usize) -> bool {
        let operator = |index: Option<usize>, brackets: &[&str]| {
            let token = index.and_then(|index| self.tokens.get(index));
            token
                .is_some_and(|token| token.kind == "op" && !brackets.contains(&token.text.as_str()))
        };
        let defines = start.checked_sub(3).is_some_and(|index| {
            self.tokens[index].text.eq_ignore_ascii_case("VAR")
                && self.tokens[start - 1].text == "="
        });
        (!defines && operator(start.checked_sub(1), &["(", ",", "{"]))
            || operator(Some(self.pos), &["(", ")", ",", "}", "."])
    }

    fn take(&mut self, text: &str) -> bool {
        if self.peek(text) {
            self.pos += 1;
            return true;
        }
        false
    }

    fn keyword(&mut self, name: &str) -> bool {
        if self
            .tokens
            .get(self.pos)
            .is_some_and(|token| token.kind == "id" && token.text.eq_ignore_ascii_case(name))
        {
            self.pos += 1;
            return true;
        }
        false
    }

    pub(super) fn date_level(&mut self, date: Node) -> Lowered<Node> {
        if self.contextual.is_none() || !self.take(".") {
            return Ok(date);
        }
        let level = self
            .tokens
            .get(self.pos)
            .filter(|token| token.kind == "col");
        let level = level.ok_or(Fail::Unsupported)?;
        let level = &level.text[1..level.text.len() - 1];
        let scope = self.contextual.as_ref().ok_or(Fail::Unsupported)?;
        if !is_field(&date) || scalar_type(&date.value) != Some(ScalarType::Date) {
            return Err(Fail::Unsupported);
        }
        let folded = |key: &str| {
            let text = date.value[key].as_str().unwrap_or_default();
            self.context.fold(text)
        };
        let own = self
            .context
            .calendars
            .get(&(folded("entity"), folded("name")));
        let mut hidden = scope
            .tables
            .iter()
            .filter(|(key, _)| key.starts_with(DATE_TABLES));
        let table = match (own, hidden.next(), hidden.next()) {
            (Some(table), ..) | (None, Some((_, table)), None) => table,
            _ => return Err(Fail::Unsupported),
        };
        let field = self.resolved_reference(table, level)?;
        self.pos += 1;
        Ok(field)
    }

    fn mentioned_field(&self, table: &Value) -> Lowered<Node> {
        for (index, token) in self.tokens.iter().enumerate() {
            let found = match (token.kind, self.tokens.get(index + 1)) {
                ("ref", _) => self.reference("ref", &token.text),
                ("id", Some(column)) if column.kind == "col" => {
                    self.resolved_reference(&token.text, &column.text[1..column.text.len() - 1])
                }
                _ => continue,
            };
            if let Ok(field) = found
                && is_field(&field)
                && field.value["entity"] == table["name"]
            {
                return Ok(field);
            }
        }
        let given = self.context.references.iter();
        let owned = given.filter(|(_, (value, _))| {
            kind(value) == "field_ref" && value["entity"] == table["name"]
        });
        let (_, (value, _)) = owned.min_by_key(|(key, _)| *key).ok_or(Fail::Unsupported)?;
        node_from_value(value.clone())
    }

    fn anchored(&self, body: Node, table: &Value) -> Lowered<Node> {
        fn placed(value: &mut Value, anchor: &Value) {
            if value["op"] == RELATED {
                value["value"] = anchor.clone();
            }
            for child in value["children"].as_array_mut().into_iter().flatten() {
                placed(child, anchor);
            }
        }
        if !reads_related(&body.value) || !table["name"].is_string() {
            return Ok(body);
        }
        let anchor = self.mentioned_field(table)?.value;
        let mut value = body.value;
        placed(&mut value, &anchor);
        node_from_value(value)
    }

    fn formula(&mut self) -> Lowered<Node> {
        let mut bindings = 0;
        while self.keyword("VAR") {
            bindings += 1;
            if bindings > MAX_VARIABLES {
                return Err(Fail::Unsupported);
            }
            let token = self.tokens.get(self.pos).ok_or(Fail::Unsupported)?;
            if token.kind != "id" {
                return Err(Fail::Unsupported);
            }
            let name = self.context.fold(&token.text);
            self.pos += 1;
            if !self.take("=") {
                return Err(Fail::Unsupported);
            }
            let value = self.expression()?;
            let value = self.placed(value)?;
            let row = self.contextual.as_ref();
            let row = row.and_then(|scope| scope.row.as_deref());
            let by_row = row.is_some() && supported_scope(&value.value, row);
            if !measure(&value) && !is_table(&value.value) && !by_row {
                return Err(Fail::Unsupported);
            }
            let scope = self.contextual.as_mut().ok_or(Fail::Unsupported)?;
            let shifted = scope.shifted;
            if scope.tables.contains_key(&name)
                || scope.variables.insert(name, (value, shifted)).is_some()
            {
                return Err(Fail::Unsupported);
            }
        }
        if bindings > 0 && !self.keyword("RETURN") {
            return Err(Fail::Unsupported);
        }
        self.expression()
    }

    fn active(&self) -> usize {
        self.contextual
            .as_ref()
            .map_or(0, |scope| scope.frames.len() - scope.barrier)
    }

    fn placed(&self, value: Node) -> Lowered<Node> {
        match &self.contextual {
            Some(scope) if self.active() > 0 && scope.row.is_none() && !scope.filtering => {
                with_row_values(value, &scope.row_columns().collect::<Vec<_>>())
            }
            _ => Ok(value),
        }
    }

    pub(super) fn row_keys(
        &self,
        function: &str,
        position: usize,
        args: &[Node],
    ) -> Option<Lowered<Row>> {
        self.contextual.as_ref()?;
        let table = match function {
            "AVERAGEX" | "SUMX" | "MINX" | "MAXX" | "COUNTX" | "COUNTAX" | "RANKX"
            | OVER_VALUES
                if position == 1 =>
            {
                0
            }
            "CONCATENATEX" if !position.is_multiple_of(2) => 0,
            "TOPN" if position > 1 && position.is_multiple_of(2) => 1,
            "ADDCOLUMNS" if position > 1 && position.is_multiple_of(2) => 0,
            _ => return None,
        };
        let table = &args.get(table)?.value;
        is_rows(table).then(|| {
            let mut added = Vec::new();
            for (index, name) in column_names(table).iter().enumerate() {
                let name = name.as_str().ok_or(Fail::Unsupported)?;
                added.push((name.to_owned(), child(table, index + 1)?));
            }
            Ok(Row {
                keys: row_columns(table),
                added,
            })
        })
    }

    pub(super) fn argument(
        &mut self,
        function: &str,
        position: usize,
        row: Option<Row>,
    ) -> Lowered<Node> {
        let Some(scope) = self.contextual.as_mut() else {
            return self.expression();
        };
        let unit = match function {
            "DATEADD" | "PARALLELPERIOD" | "DATEDIFF" => position == 2,
            "DATESINPERIOD" => position == 3,
            "CONVERT" => position == 1,
            "CROSSFILTER" => position == 2,
            _ => false,
        };
        let sorting = sorting(function, position);
        if unit || sorting {
            let token = self
                .tokens
                .get(self.pos)
                .filter(|token| token.kind == "id" || (sorting && token.kind == "num"))
                .ok_or(Fail::Unsupported)?;
            self.pos += 1;
            return named("unit", &token.text.to_ascii_uppercase(), Vec::new());
        }
        let body = matches!(
            (function, position),
            (
                "CALCULATE"
                    | "CALCULATETABLE"
                    | "TOTALYTD"
                    | "TOTALQTD"
                    | "TOTALMTD"
                    | "CLOSINGBALANCEMONTH"
                    | "CLOSINGBALANCEQUARTER"
                    | "CLOSINGBALANCEYEAR"
                    | "OPENINGBALANCEMONTH"
                    | "OPENINGBALANCEQUARTER"
                    | "OPENINGBALANCEYEAR",
                0
            )
        );
        let framed = row.is_some();
        let moved = body
            || framed
            || matches!(
                (function, position),
                ("AVERAGEX" | "SUMX" | "MINX" | "MAXX", 1)
            );
        let (filtering, barrier) = (scope.filtering, scope.barrier);
        let outer = framed.then(|| scope.variables.clone());
        if let Some(Row { keys, added }) = row {
            let repeated = |key: &Value| scope.frames.iter().flatten().any(|known| known == key);
            if keys.iter().any(repeated) {
                return Err(Fail::Unsupported);
            }
            scope.frames.push(keys);
            scope.filtering = false;
            scope.row = None;
            for (name, value) in added {
                scope.variables.insert(name, (value, scope.shifted + 1));
            }
        }
        if body {
            scope.barrier = scope.frames.len();
        }
        if body || matches!(function, "CALCULATE" | "CALCULATETABLE" | "KEEPFILTERS") {
            scope.filtering = !body;
        }
        scope.shifted += usize::from(moved);
        let nested = self
            .tokens
            .get(self.pos)
            .is_some_and(|token| token.kind == "id" && token.text.eq_ignore_ascii_case("VAR"));
        let mut result = if nested {
            let outer = scope.variables.clone();
            let result = self.formula();
            if let Some(scope) = self.contextual.as_mut() {
                scope.variables = outer;
            }
            result
        } else {
            self.expression()
        };
        if framed {
            result = result.and_then(|value| self.placed(value)).and_then(closed);
        }
        if let Some(scope) = self.contextual.as_mut() {
            scope.shifted -= usize::from(moved);
            scope.filtering = filtering;
            scope.barrier = barrier;
            if let Some(outer) = outer {
                scope.frames.pop();
                scope.variables = outer;
            }
        }
        result
    }

    pub(super) fn contextual_identifier(&self, text: &str) -> Lowered<Node> {
        let scope = self.contextual.as_ref().ok_or(Fail::Unsupported)?;
        let key = self.context.fold(text);
        let Some((value, shifted)) = scope.variables.get(&key) else {
            let table = scope.tables.get(&key).ok_or(Fail::Unsupported)?;
            return named("table", table, Vec::new());
        };
        let work = self.context.work.get().saturating_add(value.size);
        if work > REQUEST_WORK {
            return Err(Fail::Exhausted);
        }
        self.context.work.set(work);
        let levels = scope.shifted.saturating_sub(*shifted);
        let shown = if self.scalar_place(self.pos.saturating_sub(1)) {
            scalared(value.clone())?
        } else {
            value.clone()
        };
        let value = &shown;
        if is_table(&value.value) {
            if levels > 0 || scope.row.is_some() {
                return Err(Fail::Unsupported);
            }
            return Ok(value.clone());
        }
        let mut fields = Vec::new();
        outer_free_fields(&value.value, &mut fields);
        if !calculated(&value.value) || !fields.is_empty() {
            return Ok(value.clone());
        }
        let value = captured(value.clone(), levels)?;
        if scope.row.is_some() || scope.filtering {
            return named("modify", OUTER, vec![value]);
        }
        Ok(value)
    }

    pub(super) fn constructed(&mut self) -> Lowered<Node> {
        let mut rows: Vec<Node> = Vec::new();
        while rows.len() < MAX_ROWS {
            self.pos += 1;
            let start = self.pos;
            let mut cells = vec![true_node()?];
            if self.take("(") {
                cells.push(self.expression()?);
                while self.take(",") {
                    cells.push(self.expression()?);
                }
                self.close()?;
            }
            if cells.len() < 3 {
                cells.truncate(1);
                self.pos = start;
                cells.push(self.expression()?);
            }
            let scope = self.contextual.as_ref().ok_or(Fail::Unsupported)?;
            let bare = scope.filtering && scope.row.is_none();
            let cells = cells
                .into_iter()
                .map(|cell| match kind(&cell.value) {
                    "modify" if bare && cell.value["name"] == OUTER => child(&cell.value, 0),
                    _ => Ok(cell),
                })
                .map(|cell| self.placed(cell?))
                .collect::<Lowered<Vec<_>>>()?;
            let width = rows
                .first()
                .map_or(cells.len(), |row| children(&row.value).len());
            if cells.len() != width || !cells.iter().all(measure) {
                return Err(Fail::Unsupported);
            }
            rows.push(named("row", "", cells)?);
            if self.take("}") {
                let names = match width {
                    2 => vec![json!("[value]")],
                    _ => (1..width)
                        .map(|index| json!(format!("[value{index}]")))
                        .collect(),
                };
                return listing("constructed", names, rows);
            }
            if !self.peek(",") {
                break;
            }
        }
        Err(Fail::Unsupported)
    }

    fn per_row(&mut self, table: &Value) -> Lowered<Vec<Node>> {
        let start = self.pos;
        let scope = self.contextual.as_ref().ok_or(Fail::Unsupported)?;
        let (outer, level) = (scope.variables.clone(), scope.shifted);
        let mut found = Vec::new();
        for row in children(table) {
            let scope = self.contextual.as_mut().ok_or(Fail::Unsupported)?;
            for (key, cell) in column_names(table).iter().zip(&children(row)[1..]) {
                let key = key.as_str().ok_or(Fail::Unsupported)?;
                let cell = node_from_value(cell.clone())?;
                scope.variables.insert(key.to_owned(), (cell, level));
            }
            self.pos = start;
            let body = self.argument("", 0, None)?;
            let body = self.placed(body)?;
            if !measure(&body) {
                return Err(Fail::Unsupported);
            }
            found.push(body);
        }
        if let Some(scope) = self.contextual.as_mut() {
            scope.variables = outer;
        }
        Ok(found)
    }

    fn direction(&mut self, fallback: bool) -> Lowered<bool> {
        if !self.take(",") {
            return Ok(fallback);
        }
        let unit = self.argument("CONCATENATEX", 4, None)?;
        falling(Some(&unit), fallback)
    }

    pub(super) fn over_rows(&mut self, name: &str, table: &Value) -> Lowered<Node> {
        match name {
            "ADDCOLUMNS" => return self.with_columns(table),
            "CONCATENATEX" => return self.listed(table),
            _ => (),
        }
        let tests = row_tests(table)?;
        let bodies = self.per_row(table)?;
        if name == "FILTER" && bodies.iter().all(is_predicate) {
            return retested(table, tests, bodies);
        }
        if matches!(name, "COUNTX" | "COUNTAX") {
            let mut rows = Vec::new();
            for (test, body) in tests.into_iter().zip(bodies) {
                let present = binary("ne", body, blank()?)?;
                rows.push(chosen(and_filter(test, present)?, one()?)?);
            }
            return self.totalled(rows);
        }
        if !bodies.iter().all(numeric) {
            return Err(Fail::Unsupported);
        }
        let rows = tests
            .into_iter()
            .zip(bodies)
            .map(|(test, body)| chosen(test, body))
            .collect::<Lowered<Vec<_>>>()?;
        match name {
            "SUMX" => self.totalled(rows),
            "AVERAGEX" => modified("mean", "", rows),
            "MAXX" => extreme("largest", "gt", rows),
            "MINX" => extreme("smallest", "lt", rows),
            _ => Err(Fail::Unsupported),
        }
    }

    fn with_columns(&mut self, table: &Value) -> Lowered<Node> {
        let mut names = column_names(table).to_vec();
        let mut rows = children(table)
            .iter()
            .map(|row| {
                children(row)
                    .iter()
                    .map(|cell| node_from_value(cell.clone()))
                    .collect::<Lowered<Vec<_>>>()
            })
            .collect::<Lowered<Vec<_>>>()?;
        loop {
            let name = self.argument("", 0, None)?;
            let name = self.column_name(&name, &names)?;
            if !self.take(",") {
                return Err(Fail::Unsupported);
            }
            for (cells, cell) in rows.iter_mut().zip(self.per_row(table)?) {
                cells.push(cell);
            }
            names.push(name);
            if !self.take(",") {
                break;
            }
        }
        let rows = rows
            .into_iter()
            .map(|cells| named("row", "", cells))
            .collect::<Lowered<Vec<_>>>()?;
        listing("constructed", names, rows)
    }

    fn column_name(&self, name: &Node, taken: &[Value]) -> Lowered<Value> {
        let name = name.value["value"]
            .as_str()
            .filter(|name| is_column_text(name));
        let name = json!(
            self.context
                .fold(&format!("[{}]", name.ok_or(Fail::Unsupported)?))
        );
        if taken.contains(&name) {
            return Err(Fail::Unsupported);
        }
        Ok(name)
    }

    fn listed(&mut self, table: &Value) -> Lowered<Node> {
        let tests = row_tests(table)?;
        let texts = self.per_row(table)?;
        let separator = if self.take(",") && !self.peek(",") {
            self.argument("", 0, None)?
        } else {
            literal(json!(""), "string")?
        };
        let given = separator.value["value"].as_str();
        let given = given.ok_or(Fail::Unsupported)?;
        let mut rows = Vec::new();
        for (test, text) in tests.iter().cloned().zip(texts) {
            rows.push((test, piece(text, self.context)?, Vec::new()));
        }
        let mut directions = Vec::new();
        while self.take(",") {
            let keys = self.per_row(table)?;
            for ((_, _, row), key) in rows.iter_mut().zip(keys) {
                row.push(key);
            }
            directions.push(self.direction(false)?);
        }
        while let Some(descending) = directions.pop() {
            rows = ranked(rows, descending)?;
        }
        let rows = rows.into_iter().map(|(test, text, _)| (test, text));
        separated(rows.collect(), tests, given)
    }

    pub(super) fn best_rows(&mut self, count: &Node, table: &Value) -> Lowered<Node> {
        let tests = row_tests(table)?;
        let keys = self.per_row(table)?;
        let descending = self.direction(true)?;
        let whole = scalar_type(&count.value) == Some(ScalarType::Integer) && measure(count);
        if !whole || !tests.iter().all(is_true) || !keys.iter().all(numeric) {
            return Err(Fail::Unsupported);
        }
        let shape = if descending { "desc" } else { "asc" };
        let mut passing = Vec::new();
        for key in &keys {
            let mut given = vec![key.clone()];
            given.extend(keys.iter().cloned());
            let place = shaped("rank_listed", "", shape, given)?;
            let limit = coalesced(count.clone(), literal(json!(0), "integer")?)?;
            passing.push(binary("le", place, limit)?);
        }
        retested(table, tests, passing)
    }

    fn totalled(&self, rows: Vec<Node>) -> Lowered<Node> {
        if rows.len() > MAX_ADDED || rows.len() > 1 && !rows.iter().all(|row| solid(&row.value)) {
            return modified("total", "", rows);
        }
        let mut rows = rows.into_iter();
        let first = rows.next().ok_or(Fail::Unsupported)?;
        self.accumulated(first, rows.map(|row| ("add", row)).collect())
    }

    pub(super) fn accumulated(
        &self,
        first: Node,
        rest: Vec<(&'static str, Node)>,
    ) -> Lowered<Node> {
        if rest.is_empty() {
            return Ok(first);
        }
        if scalar_type(&first.value) == Some(ScalarType::Date) {
            if let [("sub", start), later @ ..] = rest.as_slice()
                && scalar_type(&start.value) == Some(ScalarType::Date)
            {
                let days = nullable(elapsed(start.clone(), first)?);
                return self.accumulated(days, later.to_vec());
            }
            if let [("add", time), later @ ..] = rest.as_slice()
                && let Some(moment) = timed(&first, time)?
            {
                return self.accumulated(moment, later.to_vec());
            }
            let days = rest.iter().try_fold(0_i64, |days, (op, term)| {
                let count = whole_literal(term)?;
                if *op == "add" {
                    days.checked_add(count)
                } else {
                    days.checked_sub(count)
                }
            });
            if let Some(days) = days {
                return shifted(first, "days", days);
            }
            let mut terms = vec![first.clone()];
            terms.extend(rest.iter().map(|(_, term)| term.clone()));
            let start = literal(json!(0), "integer")?;
            let days = self.accumulated(start, rest)?;
            return advanced(first, "days", days, &terms[1..]);
        }
        let mut open = Vec::new();
        let mut dense = false;
        for term in std::iter::once(&first).chain(rest.iter().map(|(_, term)| term)) {
            if !numeric(term) {
                return Err(Fail::Unsupported);
            }
            if solid(&term.value) {
                dense = true;
            } else if !is_blank(&term.value) {
                open.push(term.clone());
            }
        }
        if let [(op, right)] = rest.as_slice()
            && open.len() < 2
        {
            return self.arithmetic(op, guarded(first), guarded(right.clone()));
        }
        let mut total = zero_filled_term(first)?;
        for (op, term) in rest {
            self.context.spend()?;
            total = binary(op, total, zero_filled_term(term)?)?;
        }
        if dense {
            total.class = Class::Dense;
            return Ok(total);
        }
        let present = if open.len() > 1 {
            func("coalesce", open)?
        } else {
            open.pop().map_or_else(blank, Ok)?
        };
        let missing = binary("eq", present, blank()?)?;
        Ok(nullable(when(missing, blank()?, total)?))
    }

    pub(super) fn logical_or(&mut self) -> Lowered<Node> {
        let mut left = self.logical_and()?;
        while self.take("||") {
            left = logical("or", left, self.logical_and()?)?;
        }
        Ok(left)
    }

    fn logical_and(&mut self) -> Lowered<Node> {
        let mut left = self.comparison()?;
        while self.take("&&") {
            left = logical("and", left, self.comparison()?)?;
        }
        Ok(left)
    }

    fn comparison(&mut self) -> Lowered<Node> {
        let negated = self
            .tokens
            .get(self.pos)
            .is_some_and(|token| token.kind == "id" && token.text.eq_ignore_ascii_case("NOT"))
            && self
                .tokens
                .get(self.pos + 1)
                .is_none_or(|token| token.text != "(");
        if negated {
            self.pos += 1;
            self.depth += 1;
            if self.depth > PARSE_DEPTH {
                return Err(Fail::Unsupported);
            }
            let inner = self.comparison();
            self.depth -= 1;
            return not(inner?);
        }
        let left = self.concatenation()?;
        if self.keyword("IN") {
            return self.membership(&left);
        }
        let Some(token) = self.tokens.get(self.pos).filter(|token| token.kind == "op") else {
            return Ok(left);
        };
        if token.text == "==" {
            self.pos += 1;
            let right = self.concatenation()?;
            return equal("eq", left, right);
        }
        let op = match token.text.as_str() {
            "=" => "eq",
            "<>" => "ne",
            "<" => "lt",
            "<=" => "le",
            ">" => "gt",
            ">=" => "ge",
            _ => return Ok(left),
        };
        self.pos += 1;
        let right = self.concatenation()?;
        compared(op, left, right)
    }

    fn membership(&mut self, operand: &Node) -> Lowered<Node> {
        if !self.take("{") {
            let table = self.additive()?;
            if self.active() > 0 || !is_rows(&table.value) {
                return Err(Fail::Unsupported);
            }
            if is_field(operand) {
                return among(operand.clone(), &table.value);
            }
            return not(binary("eq", present_in(operand, &table.value)?, blank()?)?);
        }
        let mut tests = Vec::new();
        loop {
            let value = self.concatenation()?;
            let mut fields = Vec::new();
            outer_free_fields(&value.value, &mut fields);
            if !fields.is_empty() || tests.len() >= MAX_LISTED {
                return Err(Fail::Unsupported);
            }
            tests.push(equal("eq", operand.clone(), value)?);
            if self.take("}") {
                return balanced("or", tests);
            }
            if !self.take(",") {
                return Err(Fail::Unsupported);
            }
        }
    }

    pub(super) fn binary(&self, op: &str, left: Node, right: Node) -> Lowered<Node> {
        if self.contextual.is_some() && (!numeric(&left) || !numeric(&right)) {
            return Err(Fail::Unsupported);
        }
        binary(op, left, right)
    }

    pub(super) fn contextual_function(&self, name: &str, args: Vec<Node>) -> Lowered<Node> {
        let active = self.active();
        let table = args.first().map(|table| &table.value);
        let rows = table.is_some_and(is_rows);
        let bare = match name {
            "SUM"
            | "AVERAGE"
            | "COUNT"
            | "COUNTA"
            | "DISTINCTCOUNT"
            | "DISTINCTCOUNTNOBLANK"
            | "HASONEVALUE"
            | "SELECTEDVALUE"
            | "ISFILTERED"
            | "ISCROSSFILTERED"
            | "ISINSCOPE"
            | "MEDIAN"
            | "STDEV.S"
            | "STDEV.P"
            | "VAR.S"
            | "VAR.P"
            | "PERCENTILE.INC"
            | "FIRSTDATE"
            | "LASTDATE"
            | "STARTOFMONTH"
            | "STARTOFQUARTER"
            | "STARTOFYEAR"
            | "ENDOFMONTH"
            | "ENDOFQUARTER"
            | "ENDOFYEAR" => true,
            "MIN" | "MAX" => args.len() == 1,
            "COUNTROWS" | "ISEMPTY" => table
                .is_some_and(|table| one_column(table) || !rows && kind(table) != "constructed"),
            "AVERAGEX" | "SUMX" | "MINX" | "MAXX" | "COUNTX" | "COUNTAX" => !rows,
            _ => false,
        };
        if active == 0 || !bare {
            return self.evaluated(name, args);
        }
        let args = args
            .into_iter()
            .map(|arg| rebased(arg, active))
            .collect::<Lowered<Vec<_>>>()?;
        let value = captured(self.evaluated(name, args)?, active)?;
        let scope = self.contextual.as_ref().ok_or(Fail::Unsupported)?;
        if scope.row.is_some() || scope.filtering {
            return named("modify", OUTER, vec![value]);
        }
        Ok(value)
    }

    fn sorted(&self, order: &[Node], descending: bool) -> Lowered<Vec<Node>> {
        let mut sorts = Vec::new();
        for pair in order.chunks(2) {
            let value = &pair[0];
            let descending = falling(pair.get(1), descending)?;
            if !measure(value) {
                return Err(Fail::Unsupported);
            }
            sorts.push(if descending {
                modified("descending", "", vec![value.clone()])?
            } else {
                value.clone()
            });
        }
        Ok(sorts)
    }

    fn over_entity(&self, name: &str, args: &[Node]) -> Lowered<Option<Node>> {
        let (place, bodies) = match name {
            "TOPN" if args.len() > 2 => (1, 2),
            "RANKX" if args.len() > 2 => (0, 1),
            "SUMX" | "MINX" | "MAXX" | "COUNTX" | "COUNTAX" if args.len() == 2 => (0, 1),
            "AVERAGEX" if args.len() == 2 && kind(&args[1].value) != "measure_ref" => (0, 1),
            "FILTER" if args.len() == 2 && is_predicate(&args[1]) => (0, 1),
            _ => return Ok(None),
        };
        let step = if name == "TOPN" { 2 } else { 1 };
        let read = args[bodies..].iter().step_by(step);
        let read = read.take(if name == "RANKX" { 2 } else { usize::MAX });
        if !read.clone().all(|body| pure(&body.value)) || read.clone().all(is_literal) {
            return Ok(None);
        }
        let Some(rows) = entity_rows(&args[place].value)? else {
            return Ok(None);
        };
        if name == "FILTER" {
            return modified("filter_values", "", vec![rows, args[1].clone()]).map(Some);
        }
        let mut args = args.to_vec();
        args[place] = rows;
        self.evaluated(name, args).map(Some)
    }

    fn over_dates(&self, name: &str, args: &[Node]) -> Lowered<Option<Node>> {
        let [dates, bodies @ ..] = args else {
            return Ok(None);
        };
        if kind(&dates.value) != "reset_rows" || dates.value["op"] == "" {
            return Ok(None);
        }
        let given = columns(&dates.value);
        let field = node_from_value(given.first().ok_or(Fail::Unsupported)?.clone())?;
        let inner = match (name, bodies) {
            ("COUNTROWS", []) => distinct_values(field)?,
            ("MINX" | "MAXX", [body]) if body.value == field.value => {
                let name = name.trim_end_matches('X').to_ascii_lowercase();
                aggregate(&name, &owner(&field)?, vec![field])?
            }
            ("AVERAGEX" | "SUMX" | "MINX" | "MAXX" | "COUNTX", [body]) if pure(&body.value) => {
                let days = named("values", "", vec![field])?;
                self.evaluated(name, vec![days, body.clone()])?
            }
            ("DATESYTD" | "DATESQTD" | "DATESMTD", []) => {
                let inner = period(name, &[field])?;
                return named(CHAINED, "", vec![inner, dates.clone()]).map(Some);
            }
            _ => return Ok(None),
        };
        calculate(inner, vec![dates.clone()]).map(Some)
    }

    fn over_frame(&self, name: &str, args: &[Node]) -> Lowered<Option<Node>> {
        let [table, rest @ ..] = args else {
            return Ok(None);
        };
        if kind(&table.value) != FRAMED {
            return Ok(None);
        }
        if rest.iter().any(|arg| calculated(&arg.value)) {
            return Err(Fail::Unsupported);
        }
        let mut given = children(&table.value).iter().cloned();
        let inner = node_from_value(given.next().ok_or(Fail::Unsupported)?)?;
        let filters = given.map(node_from_value).collect::<Lowered<Vec<_>>>()?;
        let mut inner = vec![inner];
        inner.extend(rest.iter().cloned());
        if name == "FILTER" {
            let mut parts = vec![self.evaluated(name, inner)?];
            parts.extend(filters);
            return named(FRAMED, framed_name(&table.value), parts).map(Some);
        }
        let reads = [
            "COUNTROWS",
            "SUMX",
            "AVERAGEX",
            "MINX",
            "MAXX",
            "COUNTX",
            "COUNTAX",
        ];
        if !reads.contains(&name) {
            return Ok(None);
        }
        calculate(self.evaluated(name, inner)?, filters).map(Some)
    }

    fn over_every(&self, name: &str, args: &[Node]) -> Lowered<Node> {
        let [table, body, rest @ ..] = args else {
            return Err(Fail::Unsupported);
        };
        let (separator, order) = match rest {
            [] => (None, rest),
            [separator, order @ ..] if name == "CONCATENATEX" => (Some(separator), order),
            _ => return Err(Fail::Unsupported),
        };
        let separator = match separator.map(|given| kind(&given.value)) {
            None | Some("omitted") => literal(json!(""), "string")?,
            Some("literal") => separator.cloned().ok_or(Fail::Unsupported)?,
            Some(_) => return Err(Fail::Unsupported),
        };
        let entity = table.value["name"].as_str().filter(|name| !name.is_empty());
        let entity = entity.ok_or(Fail::Unsupported)?;
        let keys: Vec<&Node> = order.iter().step_by(2).collect();
        let by_row =
            |node: &Node| supported_scope(&node.value, Some(entity)) && !reads_measure(&node.value);
        if self.active() > 0 || !by_row(body) || !keys.iter().copied().all(by_row) {
            return Err(Fail::Unsupported);
        }
        let mut used = vec![&body.value];
        used.extend(keys.iter().map(|key| &key.value));
        let (rows, filters) = every_row(&table.value, &used)?;
        let shown = |node: &Node| node_from_value(row_predicate(&node.value, true)?);
        let body = shown(body)?;
        let numeric = numeric(&body);
        let found = match name {
            "CONCATENATEX" if separator.value["value"].is_string() => {
                let mut sorts = Vec::new();
                for pair in order.chunks(2) {
                    let descending = falling(pair.get(1), false)?;
                    let key = shown(&pair[0])?;
                    sorts.push(if descending {
                        modified("descending", "", vec![key])?
                    } else {
                        key
                    });
                }
                let mut given = vec![piece(body, self.context)?, rows, separator];
                given.extend(sorts);
                modified("join_values", "", given)?
            }
            "COUNTX" => {
                let missing = binary("eq", body, blank()?)?;
                let body = when(missing, blank()?, one()?)?;
                modified("sum_values", "", vec![body, rows])?
            }
            "MINX" => modified("min_values", "", vec![body, rows])?,
            "MAXX" => modified("max_values", "", vec![body, rows])?,
            "AVERAGEX" if numeric => modified("avg_values", "", vec![body, rows])?,
            "SUMX" if numeric => modified("sum_values", "", vec![body, rows])?,
            _ => return Err(Fail::Unsupported),
        };
        if filters.is_empty() {
            return Ok(found);
        }
        calculate(found, filters)
    }

    fn evaluated(&self, name: &str, mut args: Vec<Node>) -> Lowered<Node> {
        let active = self.active();
        if let Some(found) = self.over_entity(name, &args)? {
            return Ok(found);
        }
        if active == 0
            && let Some(found) = self.over_dates(name, &args)?
        {
            return Ok(found);
        }
        if active == 0
            && let Some(found) = self.over_frame(name, &args)?
        {
            return Ok(found);
        }
        if let Some(name) = name.strip_prefix(EVERY) {
            return self.over_every(name, &args);
        }
        if SCALARS.contains(&name) {
            args = args.into_iter().map(scalared).collect::<Lowered<_>>()?;
        }
        match (name, args.as_slice()) {
            (OVER_VALUES, [table, test])
                if is_rows(&table.value) && is_predicate(test) && measure(test) =>
            {
                let rows = rows_of(&table.value, active)?;
                let rows = modified("filter_values", "", vec![rows, test.clone()])?;
                carried(&table.value, rows)
            }
            ("ADDCOLUMNS", [table, added @ ..])
                if is_rows(&table.value) && !added.is_empty() && added.len().is_multiple_of(2) =>
            {
                let mut names = column_names(&table.value).to_vec();
                let mut parts = if names.is_empty() {
                    vec![table.clone()]
                } else {
                    (0..=names.len())
                        .map(|index| child(&table.value, index))
                        .collect::<Lowered<Vec<_>>>()?
                };
                let keys = row_columns(&table.value);
                for pair in added.chunks(2) {
                    let name = self.column_name(&pair[0], &names)?;
                    let repeated = |key: &Value| {
                        let key = key["name"].as_str().unwrap_or_default();
                        name == self.context.fold(&format!("[{key}]"))
                    };
                    if keys.iter().any(repeated) || !measure(&pair[1]) {
                        return Err(Fail::Unsupported);
                    }
                    names.push(name);
                    parts.push(pair[1].clone());
                }
                listing("extended", names, parts)
            }
            ("SUMMARIZE", [table, columns @ ..])
                if !columns.is_empty() && columns.iter().all(is_field) =>
            {
                let shape = match kind(&table.value) {
                    "table" => "",
                    "ALLSELECTED" => "selected",
                    "ALL" => "all",
                    _ => return Err(Fail::Unsupported),
                };
                let entity = table.value["name"].as_str().filter(|name| !name.is_empty());
                let entity = entity.ok_or(Fail::Unsupported)?;
                let mut rows = named("summarized", entity, columns.to_vec())?;
                rows.value["op"] = json!(shape);
                Ok(rows)
            }
            ("SUMMARIZE", [table, ..]) if active == 0 && kind(&table.value) == "reset_rows" => {
                let size = args[1..].iter().take_while(|arg| is_field(arg)).count();
                let (columns, added) = args[1..].split_at(size);
                let mut names = Vec::new();
                let mut bodies = Vec::new();
                for pair in added.chunks(2) {
                    let [title, body] = pair else {
                        return Err(Fail::Unsupported);
                    };
                    names.push(self.column_name(title, &names)?);
                    bodies.push(body.clone());
                }
                let taken = |column: &Node| {
                    let name = column.value["name"].as_str().unwrap_or_default();
                    names.contains(&json!(self.context.fold(&format!("[{name}]"))))
                };
                if columns.iter().any(taken) {
                    return Err(Fail::Unsupported);
                }
                grouped(&table.value, columns, names, bodies)
            }
            ("LASTNONBLANK" | "FIRSTNONBLANK", [column, body]) if active == 0 && measure(body) => {
                let shape = if name == "LASTNONBLANK" { "max" } else { "min" };
                let given = vec![column.clone(), body.clone()];
                node(NONBLANK, Value::Null, "unknown", "", "", shape, given)
            }
            ("LASTNONBLANKVALUE" | "FIRSTNONBLANKVALUE", [column, body])
                if active == 0 && measure(body) =>
            {
                let name = name.trim_end_matches("VALUE");
                let last = self.evaluated(name, vec![column.clone(), body.clone()])?;
                calculate(body.clone(), vec![last])
            }
            ("TREATAS", [table, column])
                if kind(&table.value) == "constructed" && is_field(column) =>
            {
                let mut tests = Vec::new();
                for row in children(&table.value) {
                    let [test, value] = children(row) else {
                        return Err(Fail::Unsupported);
                    };
                    let value = node_from_value(value.clone())?;
                    let dated = scalar_type(&value.value) == Some(ScalarType::Date)
                        && scalar_type(&column.value) == Some(ScalarType::Date)
                        && measure(&value);
                    if test["value"] != true || !(is_literal(&value) || dated) {
                        return Err(Fail::Unsupported);
                    }
                    tests.push(equal("eq", column.clone(), value)?);
                }
                named("replacing", "", vec![balanced("or", tests)?])
            }
            ("CONTAINS", [table, searched, field])
                if active == 0
                    && row_columns(&table.value) == std::slice::from_ref(&searched.value) =>
            {
                among(field.clone(), &table.value)
            }
            ("TREATAS", [table, column]) if active == 0 => {
                named("replacing", "", vec![among(column.clone(), &table.value)?])
            }
            ("CALCULATETABLE", [table]) => Ok(table.clone()),
            ("CALCULATETABLE", [table, filters @ ..]) if active == 0 && !filters.is_empty() => {
                named(FRAMED, framed_name(&table.value), args.clone())
            }
            ("TOPN", [count, table, order @ ..])
                if active == 0
                    && !framed_name(&table.value).is_empty()
                    && !is_rows(&table.value)
                    && !order.is_empty()
                    && order.iter().step_by(2).all(is_field)
                    && whole_literal(count).is_some() =>
            {
                let mut given = vec![table.clone(), count.clone()];
                for pair in order.chunks(2) {
                    given.push(if falling(pair.get(1), true)? {
                        modified("descending", "", vec![pair[0].clone()])?
                    } else {
                        pair[0].clone()
                    });
                }
                named(RANKED, framed_name(&table.value), given)
            }
            ("COUNTROWS", [rows]) if active == 0 && kind(&rows.value) == RANKED => {
                let (rows, filters) = every_row(&rows.value, &[])?;
                let count = modified("sum_values", "", vec![one()?, rows])?;
                if filters.is_empty() {
                    return Ok(count);
                }
                calculate(count, filters)
            }
            ("TOPN", [count, table, order @ ..])
                if is_rows(&table.value)
                    && !order.is_empty()
                    && scalar_type(&count.value) == Some(ScalarType::Integer)
                    && measure(count) =>
            {
                let mut given = vec![rows_of(&table.value, active)?, count.clone()];
                given.extend(self.sorted(order, true)?);
                carried(&table.value, modified("top_values", "", given)?)
            }
            ("CONCATENATEX", [table, body, rest @ ..])
                if is_rows(&table.value) && measure(body) =>
            {
                let separator = match rest.first() {
                    Some(given) if scalar_type(&given.value) == Some(ScalarType::Text) => {
                        Some(given.clone()).filter(is_literal)
                    }
                    Some(given) if kind(&given.value) != "omitted" => None,
                    _ => Some(literal(json!(""), "string")?),
                }
                .ok_or(Fail::Unsupported)?;
                let order = rest.get(1..).unwrap_or_default();
                let mut given = vec![
                    piece(body.clone(), self.context)?,
                    rows_of(&table.value, active)?,
                    separator,
                ];
                given.extend(self.sorted(order, false)?);
                modified("join_values", "", given)
            }
            ("RANKX", [table, current, body, rest @ ..])
                if is_rows(&table.value) && rest.len() < 4 =>
            {
                let given = |index: usize| {
                    rest.get(index)
                        .filter(|value| kind(&value.value) != "omitted")
                };
                let unit = |index: usize| given(index).map(|unit| unit.value["name"].as_str());
                let current = given(0).unwrap_or(current);
                let order = match unit(1) {
                    None | Some(Some("DESC" | "FALSE" | "0")) => "desc",
                    Some(Some("ASC" | "TRUE" | "1")) => "asc",
                    _ => return Err(Fail::Unsupported),
                };
                let ties = match unit(2) {
                    None | Some(Some("SKIP")) => "skip",
                    Some(Some("DENSE")) => "dense",
                    _ => return Err(Fail::Unsupported),
                };
                let current = self.placed(current.clone())?;
                if ![&current, body]
                    .into_iter()
                    .all(|value| measure(value) && numeric(value))
                {
                    return Err(Fail::Unsupported);
                }
                let rows = rows_of(&table.value, active)?;
                let shape = format!("{order}_{ties}");
                shaped("rank_values", "", &shape, vec![body.clone(), current, rows])
            }
            ("COUNTROWS", [rows]) if is_rows(&rows.value) && !one_column(&rows.value) => {
                let rows = rows_of(&rows.value, active)?;
                modified("sum_values", "", vec![one()?, rows])
            }
            ("AVERAGEX" | "SUMX" | "MINX" | "MAXX" | "COUNTX" | "COUNTAX", [table, body])
                if is_rows(&table.value) =>
            {
                let dated = scalar_type(&body.value) == Some(ScalarType::Date);
                let text = scalar_type(&body.value) == Some(ScalarType::Text);
                if !measure(body) {
                    return Err(Fail::Unsupported);
                }
                let rows = rows_of(&table.value, active)?;
                let body = args.remove(1);
                let (name, body) = match name {
                    "COUNTX" | "COUNTAX" => {
                        let missing = binary("eq", body, blank()?)?;
                        ("sum_values", when(missing, blank()?, one()?)?)
                    }
                    "MINX" if dated || text || numeric(&body) => ("min_values", body),
                    "MAXX" if dated || text || numeric(&body) => ("max_values", body),
                    "AVERAGEX" if numeric(&body) => ("avg_values", body),
                    "SUMX" if numeric(&body) => ("sum_values", body),
                    _ => return Err(Fail::Unsupported),
                };
                modified(name, "", vec![body, rows])
            }
            ("TRUE" | "FALSE", []) => literal(json!(name == "TRUE"), "boolean"),
            ("BLANK", []) => blank(),
            ("ISINSCOPE", [field]) if is_field(field) => modified("in_scope", "", args),
            ("ISFILTERED", [field]) if is_field(field) => modified("is_filtered", "", args),
            ("ISCROSSFILTERED", [field]) if is_field(field) => {
                modified("is_cross_filtered", "", args)
            }
            ("ISCROSSFILTERED", [table]) if kind(&table.value) == "table" => {
                let field = self.mentioned_field(&table.value)?;
                modified("is_cross_filtered", "", vec![field])
            }
            ("SWITCH", [_, pairs @ ..])
                if pairs
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .all(|[test, _]| is_predicate(test)) =>
            {
                lower_switch(args)
            }
            ("SWITCH", [subject, rest @ ..])
                if rest.len() > 1
                    && !(is_literal(subject) && subject.value["value"].is_boolean())
                    && scalar_type(&subject.value).is_some() =>
            {
                let mut cases = args.into_iter();
                let subject = cases.next().ok_or(Fail::Unsupported)?;
                let mut lowered = vec![true_node()?];
                let mut cases = cases.collect::<Vec<_>>().into_iter().peekable();
                while let Some(case) = cases.next() {
                    if cases.peek().is_none() {
                        lowered.push(case);
                        break;
                    }
                    if !is_literal(&case) || is_blank(&case.value) {
                        return Err(Fail::Unsupported);
                    }
                    lowered.push(compared("eq", subject.clone(), case)?);
                    lowered.push(cases.next().ok_or(Fail::Unsupported)?);
                }
                lower_switch(lowered)
            }
            ("NOT", [_]) => not(args.remove(0)),
            ("AND", [_, _]) => logical("and", args.remove(0), args.remove(0)),
            ("OR", [_, _]) => logical("or", args.remove(0), args.remove(0)),
            ("COALESCE", [_, _, ..]) if shared_type_of(&args).is_some() => func("coalesce", args),
            ("DISTINCTCOUNT", [field]) if is_field(field) => distinct_values(args.remove(0)),
            ("DISTINCTCOUNTNOBLANK", [field]) if is_field(field) => {
                aggregate("count_distinct", &owner(field)?, args)
            }
            ("VALUES" | "DISTINCT", [field]) if is_field(field) => {
                let mut values = named("values", "", args)?;
                values.value["distinct"] = json!(name == "DISTINCT");
                Ok(values)
            }
            ("HASONEVALUE", [field]) if is_field(field) => {
                binary("eq", distinct_values(args.remove(0))?, one()?)
            }
            ("ISBLANK", [arg]) if scalar_type(&arg.value).is_some() => {
                binary("eq", args.remove(0), blank()?)
            }
            ("SUM" | "AVERAGE" | "MIN" | "MAX", [field]) if is_field(field) => {
                let name = match name {
                    "SUM" => "sum",
                    "AVERAGE" => "avg",
                    "MIN" => "min",
                    _ => "max",
                };
                aggregate(name, &owner(field)?, args)
            }
            ("MEDIAN" | "STDEV.S" | "STDEV.P" | "VAR.S" | "VAR.P", [field])
                if is_field(field) && numeric(field) =>
            {
                statistic(name, args.remove(0), "")
            }
            ("PERCENTILE.INC", [field, place])
                if is_field(field) && numeric(field) && is_literal(place) =>
            {
                let place = place.value["value"].as_f64().ok_or(Fail::Unsupported)?;
                if !(0.0..=1.0).contains(&place) {
                    return Err(Fail::Unsupported);
                }
                statistic(name, args.remove(0), &place.to_string())
            }
            ("RELATED", [field]) if is_field(field) => {
                let table = self
                    .contextual
                    .as_ref()
                    .and_then(|scope| scope.row.as_deref());
                let mut field = args.remove(0);
                field.value["op"] = json!(RELATED);
                if let Some(table) = table {
                    let anchor = self.mentioned_field(&json!({"name":table}))?;
                    field.value["value"] = anchor.value;
                }
                Ok(field)
            }
            ("MIN" | "MAX", [left, right]) if numeric(left) && numeric(right) => {
                let missing = binary("eq", func("coalesce", args.clone())?, blank()?)?;
                let left = zero_filled_term(args.remove(0))?;
                let right = zero_filled_term(args.remove(0))?;
                let op = if name == "MIN" { "lt" } else { "gt" };
                let ahead = binary(op, left.clone(), right.clone())?;
                when(missing, blank()?, when(ahead, left, right)?)
            }
            ("COUNT" | "COUNTA", [field]) if is_field(field) => {
                let entity = owner(field)?;
                let present = binary("ne", args.remove(0), blank()?)?;
                aggregate("sum", &entity, vec![one()?, present])
            }
            ("KEEPFILTERS", [_]) => kept(args.remove(0)),
            ("ALLEXCEPT", [table, fields @ ..])
                if kind(&table.value) == "table"
                    && !fields.is_empty()
                    && fields.iter().all(is_field) =>
            {
                let entity = table.value["name"].as_str().ok_or(Fail::Unsupported)?;
                named("spared", entity, fields.to_vec())
            }
            ("USERELATIONSHIP", [from, to]) if is_field(from) && is_field(to) => {
                named(LINKED, "", args)
            }
            ("CROSSFILTER", [from, to, unit])
                if is_field(from) && is_field(to) && unit.value["name"] == "BOTH" =>
            {
                args.pop();
                named(CROSSED, "", args)
            }
            ("EVALUATEANDLOG", [_, ..]) => Ok(args.remove(0)),
            ("ALL" | "REMOVEFILTERS", []) => named("ALL", "", args),
            ("ALLSELECTED", []) => named("ALLSELECTED", "", args),
            ("ALL" | "ALLNOBLANKROW" | "REMOVEFILTERS", [_, ..]) if args.iter().all(is_field) => {
                let mut cleared = named("cleared", "", args)?;
                cleared.value["distinct"] = json!(name == "ALLNOBLANKROW");
                Ok(cleared)
            }
            ("ALLSELECTED", [_, ..]) if args.iter().all(is_field) => named("restored", "", args),
            ("ALL" | "ALLNOBLANKROW" | "REMOVEFILTERS" | "ALLSELECTED", [table])
                if kind(&table.value) == "table" =>
            {
                let rows = if name == "ALLSELECTED" { name } else { "ALL" };
                let entity = table.value["name"].as_str().ok_or(Fail::Unsupported)?;
                named(rows, entity, Vec::new())
            }
            ("FILTER", [_, _]) => {
                let table = args.remove(0);
                let whole = ["table", "filtered_table", "ALL", "ALLSELECTED"];
                if whole.contains(&kind(&table.value)) && reads_measure(&args[0].value) {
                    return Err(Fail::Unsupported);
                }
                filtered(&table, args.remove(0))
            }
            ("COUNTROWS", [rows]) if kind(&rows.value) == "constructed" => {
                let mut counts = Vec::new();
                for row in children(&rows.value) {
                    let test = children(row).first().ok_or(Fail::Unsupported)?;
                    counts.push(chosen(node_from_value(test.clone())?, one()?)?);
                }
                self.totalled(counts)
            }
            ("COUNTROWS", [rows]) => counted(rows),
            ("ISEMPTY", [rows]) if kind(&rows.value) == "constructed" => {
                not(balanced("or", row_tests(&rows.value)?)?)
            }
            ("ISEMPTY", [_]) => {
                let zero = literal(json!(0), "integer")?;
                let count = coalesced(self.evaluated("COUNTROWS", args)?, zero.clone())?;
                binary("eq", count, zero)
            }
            ("AVERAGEX", [table, metric])
                if kind(&table.value) == "table" && kind(&metric.value) == "measure_ref" =>
            {
                let entity = table.value["name"].as_str().ok_or(Fail::Unsupported)?;
                modified("average_rows", entity, vec![metric.clone()])
            }
            ("AVERAGEX", [table, field])
                if kind(&table.value) == "table"
                    && is_field(field)
                    && table.value["name"] == field.value["entity"] =>
            {
                aggregate("avg", &owner(field)?, vec![field.clone()])
            }
            ("COUNTAX" | "COUNTX" | "SUMX" | "MINX" | "MAXX" | "AVERAGEX", [_, _]) => {
                let table = args.remove(0);
                let body = self.anchored(args.remove(0), &table.value)?;
                iterated(name, &table.value, body)
            }
            ("CALCULATE", [_, filters @ ..])
                if active > 0
                    && filters.iter().any(|filter| {
                        matches!(
                            kind(&filter.value),
                            "table"
                                | "filtered_table"
                                | "filtered_values"
                                | "prior_rows"
                                | "modify"
                                | LINKED
                                | NONBLANK
                                | CHAINED
                                | CROSSED
                                | FRAMED
                        )
                    }) =>
            {
                Err(Fail::Unsupported)
            }
            ("CALCULATE", [body, table]) if kind(&table.value) == "table" => {
                counted_through(body, &table.value)
            }
            ("CALCULATE", [_, ..]) => {
                let body = args.remove(0);
                calculate(body, args)
            }
            ("TOTALYTD", [body, date]) if measure(body) && is_field(date) => {
                let date = date.clone();
                enclosed(args.remove(0), &|leaf| {
                    modified("year_to_date", "", vec![leaf, date.clone()])
                })
            }
            (
                "FIRSTDATE" | "LASTDATE" | "STARTOFMONTH" | "STARTOFQUARTER" | "STARTOFYEAR"
                | "ENDOFMONTH" | "ENDOFQUARTER" | "ENDOFYEAR",
                [date],
            ) => boundary(name, date),
            ("OPENINGBALANCEMONTH" | "OPENINGBALANCEQUARTER" | "OPENINGBALANCEYEAR", [_, date]) => {
                let first = opening(name.trim_start_matches("OPENINGBALANCE"), date)?;
                calculate(args.remove(0), vec![first])
            }
            ("TOTALYTD", [_, date, end]) if is_field(date) && is_literal(end) => {
                let rows = period("DATESYTD", &args[1..])?;
                calculate(args.remove(0), vec![rows])
            }
            ("TOTALYTD" | "TOTALQTD" | "TOTALMTD", [_, dates])
                if kind(&dates.value) == "reset_rows" && dates.value["op"] != "" =>
            {
                let given = columns(&dates.value);
                let field = node_from_value(given.first().ok_or(Fail::Unsupported)?.clone())?;
                let dates = args.remove(1);
                let inner = self.evaluated(name, vec![args.remove(0), field])?;
                calculate(inner, vec![dates])
            }
            ("CLOSINGBALANCEMONTH" | "CLOSINGBALANCEQUARTER" | "CLOSINGBALANCEYEAR", [_, date]) => {
                let last = boundary(&name.replace("CLOSINGBALANCE", "ENDOF"), date)?;
                calculate(args.remove(0), vec![last])
            }
            ("TOTALQTD" | "TOTALMTD", [_, date]) => {
                let dates = name.replace("TOTAL", "DATES");
                let rows = period(&dates, std::slice::from_ref(date))?;
                calculate(args.remove(0), vec![rows])
            }
            (
                "DATEADD" | "PARALLELPERIOD" | "SAMEPERIODLASTYEAR" | "DATESYTD" | "DATESQTD"
                | "DATESMTD" | "PREVIOUSDAY" | "PREVIOUSMONTH" | "PREVIOUSQUARTER" | "PREVIOUSYEAR"
                | "NEXTDAY" | "NEXTMONTH" | "NEXTQUARTER" | "NEXTYEAR" | "DATESINPERIOD"
                | "DATESBETWEEN",
                _,
            ) => period(name, &args),
            ("SELECTEDVALUE", [field]) if is_field(field) => {
                args.push(blank()?);
                modified("selected_value", "", args)
            }
            ("SELECTEDVALUE", [field, default]) if is_field(field) && is_literal(default) => {
                modified("selected_value", "", args)
            }
            ("SELECTEDVALUE", [field, default]) if is_field(field) && measure(default) => {
                let single = binary("eq", distinct_values(field.clone())?, one()?)?;
                let found = modified("selected_value", "", vec![field.clone(), blank()?])?;
                self.evaluated("IF", vec![single, found, args.remove(1)])
            }
            ("ISONORAFTER", [_, _, ..]) => {
                let mut later = literal(json!(false), "boolean")?;
                let mut keys = Vec::new();
                let mut given = args.into_iter().peekable();
                while let (Some(value), Some(limit)) = (given.next(), given.next()) {
                    let unit = given.next_if(|unit| kind(&unit.value) == "unit");
                    keys.push((value, limit, falling(unit.as_ref(), false)?));
                }
                let last = keys.len().saturating_sub(1);
                for (index, (value, limit, descending)) in keys.into_iter().enumerate().rev() {
                    let op = match (descending, index == last) {
                        (true, true) => "le",
                        (true, false) => "lt",
                        (false, true) => "ge",
                        (false, false) => "gt",
                    };
                    let ahead = compared(op, value.clone(), limit.clone())?;
                    later = if index == last {
                        ahead
                    } else {
                        let same = equal("eq", value, limit)?;
                        logical("or", ahead, logical("and", same, later)?)?
                    };
                }
                Ok(later)
            }
            ("LOOKUPVALUE", [_, _, _, ..]) => {
                let mut given = Vec::with_capacity(args.len());
                for (index, arg) in args.into_iter().enumerate() {
                    let searched = index > 0 && index.is_multiple_of(2);
                    given.push(if searched { self.placed(arg)? } else { arg });
                }
                looked_up(given)
            }
            ("MROUND", [value, step]) if numeric(value) && numeric(step) && is_literal(step) => {
                modified("multiple_round", "", args)
            }
            ("DIVIDE", [_, _]) => self.binary("div", args.remove(0), args.remove(0)),
            ("DIVIDE", [_, _, alternate]) if is_blank(&alternate.value) => {
                self.binary("div", args.remove(0), args.remove(0))
            }
            ("CONCATENATE", [_, _]) => joined(args, self.context),
            ("COMBINEVALUES", [separator, first, rest @ ..])
                if is_literal(separator) && separator.value["value"].is_string() =>
            {
                let mut parts = vec![first.clone()];
                for part in rest {
                    parts.extend([separator.clone(), part.clone()]);
                }
                joined(parts, self.context)
            }
            ("IF", [condition, _, rest @ ..])
                if rest.len() < 2 && !is_predicate(condition) && numeric(condition) =>
            {
                args[0] = compared("ne", condition.clone(), literal(json!(0), "integer")?)?;
                self.evaluated(name, args)
            }
            ("IF", [condition, _, rest @ ..]) if is_predicate(condition) && rest.len() < 2 => {
                if rest.is_empty() {
                    args.push(blank()?);
                }
                for branch in &mut args[1..] {
                    if kind(&branch.value) == FAILURE {
                        *branch = unavailable()?;
                    }
                }
                emptied(&mut args[1..])?;
                args[1] = known_single(&args[1], &args[0])?;
                if let [_, field, other] = args.as_slice()
                    && field.value["name"] == "selected_value"
                    && scalar_type(&field.value) == Some(ScalarType::Integer)
                    && scalar_type(&other.value) == Some(ScalarType::Text)
                    && is_literal(other)
                    && is_blank(&child(&field.value, 1)?.value)
                {
                    let field = child(&field.value, 0)?;
                    if args[0].value == binary("eq", distinct_values(field.clone())?, one()?)?.value
                    {
                        return modified("selected_value", "", vec![field, args.remove(2)]);
                    }
                }
                shared_type_of(&args[1..]).ok_or(Fail::Unsupported)?;
                Ok(nullable(named("conditional", "", args)?))
            }
            ("LEFT", [field, length])
                if is_field(field)
                    && scalar_type(&field.value) == Some(ScalarType::Unknown)
                    && length.value["value"].as_u64() == Some(1) =>
            {
                args.insert(1, literal(json!(0), "integer")?);
                func("substring", args)
            }
            ("ERROR", [text]) if scalar_type(&text.value) == Some(ScalarType::Text) => {
                named(FAILURE, "", Vec::new())
            }
            ("VALUE", [prefix]) if prefix.value["name"] == "substring" => node(
                "func",
                Value::Null,
                "unknown",
                "to_integer",
                "",
                "exact",
                args,
            ),
            _ => scalar_function(name, args, self.context),
        }
    }
}

fn shared_type_of(nodes: &[Node]) -> Option<ScalarType> {
    nodes.iter().try_fold(ScalarType::Blank, |found, node| {
        common_type(found, scalar_type(&node.value)?)
    })
}

fn guarded(mut term: Node) -> Node {
    if !is_blank(&term.value) {
        term.class = if solid(&term.value) {
            Class::Dense
        } else {
            Class::Nullable
        };
    }
    term
}

fn zero_filled_term(term: Node) -> Lowered<Node> {
    let zero = literal(json!(0), "integer")?;
    if is_blank(&term.value) {
        return Ok(zero);
    }
    coalesced(term, zero)
}

fn chosen(test: Node, value: Node) -> Lowered<Node> {
    if is_literal(&test) && test.value["value"] == true {
        return Ok(value);
    }
    when(test, value, blank()?)
}

fn mirrored(op: &str) -> &str {
    match op {
        "lt" => "gt",
        "le" => "ge",
        "gt" => "lt",
        "ge" => "le",
        _ => op,
    }
}

fn zero_passes(op: &str, zero: &Value, given: &Value) -> bool {
    let order = match (zero, given) {
        (Value::Number(zero), Value::Number(given)) => zero
            .as_f64()
            .zip(given.as_f64())
            .and_then(|(zero, given)| zero.partial_cmp(&given)),
        (Value::String(zero), Value::String(given)) => Some(zero.cmp(given)),
        (Value::Bool(zero), Value::Bool(given)) => Some(zero.cmp(given)),
        _ => None,
    };
    order.is_some_and(|order| match op {
        "eq" => order.is_eq(),
        "ne" => order.is_ne(),
        "lt" => order.is_lt(),
        "le" => order.is_le(),
        "gt" => order.is_gt(),
        _ => order.is_ge(),
    })
}

pub(super) fn equal(op: &str, left: Node, right: Node) -> Lowered<Node> {
    let common = compared_type(&left, &right).ok_or(Fail::Unsupported)?;
    let cased = |operand: &Node| {
        !is_literal(operand)
            || operand.value["value"]
                .as_str()
                .is_some_and(|text| text.chars().any(char::is_alphabetic))
    };
    if common == ScalarType::Text && cased(&left) && cased(&right) {
        return node(
            "binary",
            Value::Null,
            "string",
            "",
            "",
            op,
            vec![left, right],
        );
    }
    binary(op, left, right)
}

fn compared(op: &str, left: Node, right: Node) -> Lowered<Node> {
    if is_literal(&left) && !is_literal(&right) {
        return compared(mirrored(op), right, left);
    }
    let equality = matches!(op, "eq" | "ne");
    let common = compared_type(&left, &right).ok_or(Fail::Unsupported)?;
    if common == ScalarType::Text && !equality {
        return Err(Fail::Unsupported);
    }
    let Some(zero) = zero_of(common)? else {
        if common == ScalarType::Blank {
            return Err(Fail::Unsupported);
        }
        return binary(op, left, right);
    };
    let [left, right] = [left, right].map(|operand| {
        if is_blank(&operand.value) {
            zero.clone()
        } else {
            operand
        }
    });
    let unaffected = is_literal(&right)
        && (equality || !measure(&left))
        && zero_passes(op, &zero.value["value"], &right.value["value"]) == (op == "ne");
    let (left, right) = if unaffected {
        (left, right)
    } else {
        (coalesced(left, zero.clone())?, coalesced(right, zero)?)
    };
    if equality {
        return equal(op, left, right);
    }
    binary(op, left, right)
}

fn logical(op: &str, left: Node, right: Node) -> Lowered<Node> {
    if !is_predicate(&left) || !is_predicate(&right) {
        return Err(Fail::Unsupported);
    }
    binary(op, left, right)
}

pub(super) fn aggregate(name: &str, entity: &str, args: Vec<Node>) -> Lowered<Node> {
    Ok(nullable(node(
        "agg",
        Value::Null,
        "unknown",
        name,
        entity,
        "",
        args,
    )?))
}

pub(super) fn and_filter(left: Node, right: Node) -> Lowered<Node> {
    if is_literal(&left) && left.value["value"] == true {
        return Ok(right);
    }
    if is_literal(&right) && right.value["value"] == true {
        return Ok(left);
    }
    binary("and", left, right)
}

pub(super) fn node_from_value(value: Value) -> Lowered<Node> {
    Ok(Node {
        size: count_nodes(&value).map_err(|()| Fail::Unsupported)?,
        bytes: encoded_len(&value)?,
        height: tree_height(&value),
        value,
        class: Class::Other,
        column_type: ColumnType::Unknown,
    })
}

fn tree_height(value: &Value) -> usize {
    1 + children(value).iter().map(tree_height).max().unwrap_or(0)
}

fn untyped(mut value: Value) -> Value {
    if matches!(kind(&value), "field_ref" | "measure_ref") {
        value["op"] = json!("");
        value["value"] = Value::Null;
        value["data_type"] = json!("unknown");
    }
    if let Some(children) = value["children"].as_array_mut() {
        for child in children {
            *child = untyped(child.take());
        }
    }
    value
}

fn name(value: &Value) -> Result<&str, ()> {
    let name = scalar(value)?;
    if name.trim().is_empty() {
        return Err(());
    }
    Ok(name)
}

impl<'a> Parser<'a> {
    fn within(
        text: &str,
        entity: &'a str,
        regex: &Regex,
        tables: &'a HashMap<String, String>,
        context: &'a Context,
    ) -> Lowered<Self> {
        Ok(Self {
            tokens: tokenize(text, regex, context)?,
            pos: 0,
            depth: 0,
            visits: 0,
            context,
            contextual: Some(Scope {
                row: None,
                entity,
                tables,
                variables: HashMap::new(),
                shifted: 0,
                filtering: false,
                frames: Vec::new(),
                barrier: 0,
            }),
        })
    }
}

fn formula(
    text: &str,
    entity: &str,
    regex: &Regex,
    tables: &HashMap<String, String>,
    context: &Context,
) -> Lowered<Node> {
    let mut parser = Parser::within(text, entity, regex, tables, context)?;
    let result = scalared(parser.formula()?)?;
    if parser.pos != parser.tokens.len() || !measure(&result) || captures(&result.value) {
        return Err(Fail::Unsupported);
    }
    let counted = children(&result.value).first();
    if result.value["name"] == "coalesce"
        && let Some(length) = counted.filter(|inner| inner["name"] == "length")
    {
        return node_from_value(length.clone());
    }
    Ok(result)
}

fn mentioned(text: &str, regex: &Regex, context: &Context) -> Result<HashSet<String>, ()> {
    let tokens = match tokenize(text, regex, context) {
        Ok(tokens) => tokens,
        Err(Fail::Unsupported) => return Ok(HashSet::new()),
        Err(Fail::Exhausted) => return Err(()),
    };
    Ok(tokens
        .iter()
        .filter(|token| matches!(token.kind, "col" | "ref"))
        .filter_map(|token| token.text.trim_end_matches(']').rsplit('[').next())
        .map(|name| context.fold(name))
        .collect())
}

fn type_name(found: ScalarType) -> Option<&'static str> {
    Some(match found {
        ScalarType::Number => "decimal",
        ScalarType::Integer => "integer",
        ScalarType::Text => "string",
        ScalarType::Boolean => "boolean",
        ScalarType::Date => "date",
        ScalarType::Blank | ScalarType::Unknown => return None,
    })
}

fn learn(context: &Context, key: &str, found: Option<ScalarType>) {
    let Some(name) = found.and_then(type_name) else {
        return;
    };
    context
        .types
        .borrow_mut()
        .entry(key.to_owned())
        .or_insert(name);
}

fn learn_given(context: &Context, given: &[(String, &str, &Value)]) -> bool {
    loop {
        if context.expired() {
            return false;
        }
        let known = context.types.borrow().len();
        for (key, entity, expression) in given {
            if context.measures.contains_key(key) && !context.types.borrow().contains_key(key) {
                let found = scalar_type(&with_types(expression, entity, context));
                learn(context, key, found);
            }
        }
        if context.types.borrow().len() == known {
            return true;
        }
    }
}

fn with_types(value: &Value, owner: &str, context: &Context) -> Value {
    let mut result = value.clone();
    let name = context.fold(value["name"].as_str().unwrap_or_default());
    match kind(value) {
        "field_ref" => {
            let entity = value["entity"].as_str().filter(|entity| !entity.is_empty());
            let key = (context.fold(entity.unwrap_or(owner)), name);
            result["data_type"] = context
                .references
                .get(&key)
                .map_or_else(|| json!("unknown"), |(field, _)| field["data_type"].clone());
        }
        "measure_ref" => {
            let types = context.types.borrow();
            result["data_type"] = json!(types.get(&name).copied().unwrap_or("unknown"));
        }
        _ => {
            result["children"] = children(value)
                .iter()
                .map(|child| with_types(child, owner, context))
                .collect();
        }
    }
    result
}

impl Style {
    pub(super) fn new(culture: &str) -> Self {
        Self {
            speech: super::functions::speech(culture),
            american: culture.eq_ignore_ascii_case("en-US"),
            separators: separators(culture),
        }
    }
}

fn separators(culture: &str) -> (char, char) {
    let culture = culture.to_ascii_lowercase();
    SEPARATED
        .iter()
        .find(|(_, names)| names.split(' ').any(|name| name == culture))
        .map_or(('.', ','), |(group, _)| (',', *group))
}

pub(super) fn compile(request: &Value) -> Result<Value, ()> {
    compile_after(request, 0, Instant::now() + DEADLINE)
}

pub(super) fn compile_after(request: &Value, spent: usize, deadline: Instant) -> Result<Value, ()> {
    let culture = match request.get("culture") {
        Some(culture) => Some(culture.as_str().ok_or(())?),
        None => None,
    };
    let calendars = match request.get("calendars") {
        Some(calendars) => Some(calendars.as_array().ok_or(())?),
        None => None,
    };
    let columns = match request.get("columns") {
        Some(columns) => Some(columns.as_array().ok_or(())?),
        None => None,
    };
    let extra = usize::from(culture.is_some())
        + usize::from(calendars.is_some())
        + usize::from(columns.is_some());
    if request.as_object().ok_or(())?.len() != 4 + extra {
        return Err(());
    }
    let expressions = request["expressions"].as_array().ok_or(())?;
    let measures = request["measures"].as_array().ok_or(())?;
    let fields = request["fields"].as_array().ok_or(())?;
    if expressions.len() > EXPRESSIONS
        || measures.len() > REFERENCES
        || fields.len() > FIELDS
        || calendars.is_some_and(|items| items.len() > FIELDS)
        || columns.is_some_and(|items| items.len() > FIELDS)
    {
        return Err(());
    }
    let mut context = Context {
        measures: HashMap::new(),
        references: HashMap::new(),
        folds: HashMap::new(),
        digits: HashMap::new(),
        types: RefCell::new(HashMap::new()),
        style: Style::new(culture.unwrap_or_default()),
        calendars: HashMap::new(),
        deadline,
        work: Cell::new(spent),
        output: Cell::new(128),
    };
    for calendar in calendars.into_iter().flatten() {
        let [table, field, calendar] = calendar.as_array().ok_or(())?.as_slice() else {
            return Err(());
        };
        let key = (context.fold(name(table)?), context.fold(name(field)?));
        context.calendars.insert(key, name(calendar)?.to_owned());
    }
    let mut tables = HashMap::new();
    let mut ambiguous_fields = HashSet::new();
    for field in fields {
        let (table, field, data_type) = match field.as_array().map(Vec::as_slice).ok_or(())? {
            [table, field] => (table, field, "unknown"),
            [table, field, data_type] => (table, field, data_type.as_str().ok_or(())?),
            _ => return Err(()),
        };
        let data_type = match data_type {
            "string" | "integer" | "decimal" | "boolean" | "date" | "datetime" => data_type,
            _ => "unknown",
        };
        let (Ok(table), Ok(field)) = (name(table), name(field)) else {
            continue;
        };
        let table_key = context.fold(table);
        tables
            .entry(table_key.clone())
            .or_insert_with(|| table.to_owned());
        let key = (table_key, context.fold(field));
        let value = node(
            "field_ref",
            Value::Null,
            data_type,
            field,
            table,
            "",
            Vec::new(),
        )
        .map_err(|_| ())?
        .value;
        if let Some((previous, _)) = context
            .references
            .insert(key.clone(), (value.clone(), ColumnType::Unknown))
            && previous != value
        {
            ambiguous_fields.insert(key);
        }
    }
    let mut ambiguous_measures = HashSet::new();
    let mut given = Vec::new();
    for measure in measures {
        let (measure, defined) = match measure.as_array().map(Vec::as_slice) {
            Some([measure, entity, expression]) => (measure, Some((entity, expression))),
            _ => (measure, None),
        };
        let Ok(measure) = name(measure) else {
            continue;
        };
        let key = context.fold(measure);
        if let Some((entity, expression)) = defined {
            given.push((key.clone(), entity.as_str().unwrap_or_default(), expression));
        }
        if let Some(previous) = context.measures.insert(key.clone(), measure.to_owned())
            && previous != measure
        {
            ambiguous_measures.insert(key);
        }
    }
    for key in ambiguous_measures {
        context.measures.remove(&key);
    }
    for (key, entity, _) in &given {
        if let Some(canonical) = context.measures.get(key) {
            let value = named("measure_ref", canonical, Vec::new())
                .map_err(|_| ())?
                .value;
            context
                .references
                .entry((context.fold(entity), key.clone()))
                .or_insert((value, ColumnType::Unknown));
        }
    }
    let mut items = Vec::with_capacity(expressions.len());
    for expression in expressions {
        if expression.as_object().ok_or(())?.len() != 3 {
            return Err(());
        }
        let entity = name(&expression["entity"])?;
        let measure = name(&expression["name"])?;
        let text = expression["text"].as_str().ok_or(())?;
        let key = (context.fold(entity), context.fold(measure));
        items.push((entity, key.1.clone(), text));
        if let Some(canonical) = context.measures.get(&key.1) {
            let value = named("measure_ref", canonical, Vec::new())
                .map_err(|_| ())?
                .value;
            context
                .references
                .entry(key)
                .or_insert((value, ColumnType::Unknown));
        }
    }
    for key in ambiguous_fields {
        context.references.remove(&key);
    }

    let regex = Regex::new(
        r#"^(?:(?P<comment>--[^\r\n]*|//[^\r\n]*|/\*(?s:.*?)\*/)|(?P<str>"(?:[^"]|"")*")|(?P<num>\d+\.\d+|\.\d+|\d+)|(?P<ref>'(?:''|[^'])*'\s*\[[^\]]+\])|(?P<table>'(?:''|[^'])*')|(?P<col>\[[^\]]+\])|(?P<id>(?i:STDEV|VAR)\.(?i:S|P)\b|(?i:PERCENTILE\.INC)\b|[\p{L}_][\p{L}\p{N}_]*)|(?P<op>&&|\|\||==|<>|<=|>=|[+\-*/^&(),=<>{}.]))"#,
    ).map_err(|_| ())?;
    let derived = match columns {
        Some(columns) => Some(derive(columns, &regex, &tables, &mut context)?),
        None => None,
    };
    let mut lowered: Vec<Lowered<Node>> = items.iter().map(|_| Err(Fail::Unsupported)).collect();
    let mut mentions = Vec::with_capacity(items.len());
    for (_, _, text) in &items {
        mentions.push(mentioned(text, &regex, &context)?);
    }
    let mut learned: Option<HashSet<String>> = None;
    learn_given(&context, &given);
    loop {
        let mut unsure = Vec::new();
        let mut stopped = false;
        for (index, (entity, key, text)) in items.iter().enumerate() {
            let affected = learned
                .as_ref()
                .is_none_or(|names| !names.is_disjoint(&mentions[index]));
            if !affected {
                continue;
            }
            if !stopped {
                match formula(text, entity, &regex, &tables, &context) {
                    Err(Fail::Exhausted) if learned.is_none() => return Err(()),
                    Err(Fail::Exhausted) => stopped = true,
                    result => {
                        lowered[index] = result;
                        continue;
                    }
                }
            }
            lowered[index] = Err(Fail::Unsupported);
            unsure.push(key.clone());
        }
        let before: HashSet<String> = context.types.borrow().keys().cloned().collect();
        for ((_, key, _), result) in items.iter().zip(&lowered) {
            if let Ok(result) = result
                && context.measures.contains_key(key)
            {
                learn(&context, key, scalar_type(&result.value));
            }
        }
        let finished = learn_given(&context, &given);
        let new: HashSet<String> = context
            .types
            .borrow()
            .keys()
            .filter(|name| !before.contains(*name))
            .cloned()
            .collect();
        if !stopped && finished && new.is_empty() {
            break;
        }
        if stopped || !finished || context.expired() {
            if !finished {
                unsure.extend(given.iter().map(|(key, _, _)| key.clone()));
            }
            unsure.retain(|key| !context.types.borrow().contains_key(key));
            unsure.extend(new);
            forget(&context, &items, &given, &mentions, unsure, &mut lowered);
            break;
        }
        learned = Some(new);
    }
    let mut answer = settled(lowered)?;
    if let Some(derived) = derived {
        answer["columns"] = derived;
    }
    Ok(answer)
}

fn derive(
    columns: &[Value],
    regex: &Regex,
    tables: &HashMap<String, String>,
    context: &mut Context,
) -> Result<Value, ()> {
    let mut pending = Vec::with_capacity(columns.len());
    for (index, column) in columns.iter().enumerate() {
        if column.as_object().ok_or(())?.len() != 3 {
            return Err(());
        }
        let text = column["text"].as_str().ok_or(())?;
        if let (Ok(entity), Ok(field)) = (name(&column["entity"]), name(&column["name"])) {
            pending.push((index, entity, field, text));
        }
    }
    let mut found = vec![Value::Null; columns.len()];
    loop {
        let before = pending.len();
        let mut later = Vec::new();
        for (index, entity, field, text) in pending {
            let key = (context.fold(entity), context.fold(field));
            let shape = match row_formula(text, entity, regex, tables, context) {
                Ok(shape) if !context.references.contains_key(&key) => shape,
                Err(Fail::Exhausted) => return Ok(found.into()),
                _ => {
                    later.push((index, entity, field, text));
                    continue;
                }
            };
            let kind = scalar_type(&shape.value).and_then(type_name);
            let value = node(
                "field_ref",
                Value::Null,
                kind.unwrap_or("unknown"),
                field,
                entity,
                "",
                Vec::new(),
            )
            .map_err(|_| ())?
            .value;
            context.references.insert(key, (value, ColumnType::Unknown));
            found[index] = json!([untyped(shape.value), kind]);
        }
        if later.len() == before || later.is_empty() {
            return Ok(found.into());
        }
        pending = later;
    }
}

fn row_formula(
    text: &str,
    entity: &str,
    regex: &Regex,
    tables: &HashMap<String, String>,
    context: &Context,
) -> Lowered<Node> {
    let mut parser = Parser::within(text, entity, regex, tables, context)?;
    if let Some(scope) = parser.contextual.as_mut() {
        scope.row = Some(entity.to_owned());
    }
    let result = scalared(parser.formula()?)?;
    let mut fields = Vec::new();
    outer_free_fields(&result.value, &mut fields);
    if parser.pos != parser.tokens.len()
        || scalar_type(&result.value).is_none()
        || calculated(&result.value)
        || fields.iter().any(|field| field["op"] != "")
        || !supported_scope(&result.value, Some(entity))
    {
        return Err(Fail::Unsupported);
    }
    Ok(result)
}

fn read_measures(expression: &Value, context: &Context, found: &mut HashSet<String>) {
    if kind(expression) == "measure_ref" {
        found.insert(context.fold(expression["name"].as_str().unwrap_or_default()));
    }
    for child in children(expression) {
        read_measures(child, context, found);
    }
}

fn forget(
    context: &Context,
    items: &[(&str, String, &str)],
    given: &[(String, &str, &Value)],
    mentions: &[HashSet<String>],
    mut unsure: Vec<String>,
    lowered: &mut [Lowered<Node>],
) {
    let mut uses = Vec::with_capacity(given.len());
    for (_, _, expression) in given {
        let mut names = HashSet::new();
        read_measures(expression, context, &mut names);
        uses.push(names);
    }
    let mut readers: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, names) in mentions.iter().chain(&uses).enumerate() {
        for name in names {
            readers.entry(name).or_default().push(index);
        }
    }
    let types = context.types.borrow();
    let mut seen = HashSet::new();
    while let Some(name) = unsure.pop() {
        for &index in readers.get(name.as_str()).into_iter().flatten() {
            let key = if let Some((_, key, _)) = items.get(index) {
                lowered[index] = Err(Fail::Unsupported);
                key
            } else {
                &given[index - items.len()].0
            };
            if !types.contains_key(key) && seen.insert(key) {
                unsure.push(key.clone());
            }
        }
    }
}

fn settled(lowered: Vec<Lowered<Node>>) -> Result<Value, ()> {
    let mut results = Vec::with_capacity(lowered.len());
    let (mut visits, mut output) = (0, 128);
    for expression in lowered {
        let Ok(result) = expression else {
            results.push(Value::Null);
            continue;
        };
        visits += result.size;
        output += result.bytes + 1;
        if visits > MODEL_VISITS || output > OUTPUT_BYTES {
            return Err(());
        }
        results.push(untyped(result.value));
    }
    Ok(json!({"protocol":PROTOCOL,"results":results}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unusable_or_repeated_names_never_reject_the_other_measures() {
        let request = json!({"protocol":PROTOCOL,
            "expressions":[
                {"entity":"Sales","name":"Good","text":"CALCULATE([Total], Sales[Kind] = \"a\")"},
                {"entity":"Sales","name":"Bad","text":"CALCULATE([Twice], Sales[Kind] = \"a\")"}],
            "measures":["Total","Good","Bad","Twice","TWICE"," "],
            "fields":[["Sales","Kind"],["Sales"," "]]});
        let results = compile(&request).unwrap()["results"].take();
        assert!(results[0].is_object());
        assert!(results[1].is_null());
    }

    fn lowered(text: &str) -> Value {
        let request = json!({"protocol":PROTOCOL,
            "expressions":[{"entity":"Sales","name":"Result","text":text}],
            "measures":["Total","Result"],
            "fields":[["Sales","Amount"],["Sales","Cost"],["Sales","Kind"],["Calendar","Day"]]});
        compile(&request).unwrap()["results"][0].clone()
    }

    #[test]
    fn lists_and_negations_narrow_the_current_rows() {
        for text in [
            r#"CALCULATE([Total], FILTER(Sales, Sales[Kind] IN {"a", "b"}))"#,
            r#"CALCULATE([Total], FILTER(Sales, NOT(Sales[Kind] IN {"a", "b"})))"#,
            r#"CALCULATE([Total], FILTER(Sales, NOT Sales[Kind] IN {"a"}))"#,
            r#"CALCULATE([Total], KEEPFILTERS(Sales[Kind] = "a"))"#,
        ] {
            let result = lowered(text);
            assert_eq!(result["name"], "add_filter", "{text}");
            assert_eq!(result["entity"], "Sales");
            assert_eq!(result["children"][0]["kind"], "measure_ref");
        }
        let replaced = lowered(r#"CALCULATE([Total], Sales[Kind] IN {"a", "b", "c"})"#);
        assert_eq!(replaced["name"], "replace_filter");
        assert_eq!(replaced["children"][1]["op"], "or");
        assert!(lowered(r#"CALCULATE([Total], FILTER(Sales, Sales[Kind] IN {}))"#).is_null());
        let rows = lowered("CALCULATE([Total], FILTER(Sales, [Total] > 3))");
        assert_eq!(rows["name"], "add_filter");
        assert_eq!(rows["children"][1]["name"], "among_values");
    }

    #[test]
    fn values_computed_outside_the_filter_keep_their_context() {
        let result = lowered(
            "VAR last = MAX(Sales[Amount]) VAR top = CALCULATE([Total], FILTER(Sales, Sales[Amount] = last)) RETURN top",
        );
        assert_eq!(result["name"], "add_filter");
        assert_eq!(result["children"][1]["children"][1]["name"], "max");
        let running = lowered(
            "CALCULATE([Total], FILTER(ALL(Calendar), Calendar[Day] <= MAX(Calendar[Day])))",
        );
        assert_eq!(running["name"], "reset_filter");
        assert_eq!(running["entity"], "Calendar");
        let column = lowered(
            "CALCULATE([Total], FILTER(ALL(Calendar[Day]), Calendar[Day] <= MAX(Calendar[Day])))",
        );
        assert_eq!(column["name"], "replace_filter");
        assert_eq!(
            lowered("CALCULATE([Total], ALL(Sales))")["name"],
            "remove_filter"
        );
    }

    #[test]
    fn blank_tests_and_averages_over_values_keep_their_context() {
        for text in [
            "CALCULATE(COUNTROWS(Sales), ISBLANK(Sales[Kind]))",
            "CALCULATE(COUNTROWS(Sales), NOT ISBLANK(Sales[Kind]))",
        ] {
            assert_eq!(lowered(text)["name"], "replace_filter", "{text}");
        }
        let average = lowered(
            "AVERAGEX(VALUES(Sales[Kind]), VAR one = [Total] RETURN IF(one = 0, BLANK(), one))",
        );
        assert_eq!(average["name"], "avg_values");
        assert_eq!(average["children"][1]["name"], "Kind");
        let whole = lowered(r#"VAR whole = [Total] RETURN CALCULATE(whole, Sales[Kind] = "a")"#);
        assert_eq!(whole["kind"], "measure_ref");
    }

    #[test]
    fn switches_and_distinct_counts_have_exact_shapes() {
        let result = lowered(r#"SWITCH(SELECTEDVALUE(Sales[Kind]), "a", "x", "b", "y", "z")"#);
        assert_eq!(result["kind"], "conditional");
        assert_eq!(result["children"][2]["children"][2]["value"], "z");
        assert_eq!(lowered("DISTINCTCOUNT(Sales[Kind])")["kind"], "conditional");
        let product = lowered("SUMX(Sales, Sales[Amount] * Sales[Cost])");
        assert_eq!(product["kind"], "agg");
        assert_eq!(product["children"][0]["op"], "mul");
        assert!(lowered(r#"SWITCH(SELECTEDVALUE(Sales[Kind]), "a", 1, "b", "y")"#).is_null());
    }

    fn shown(value: &Value) -> String {
        let args: Vec<String> = children(value).iter().map(shown).collect();
        let text = |key: &str| value[key].as_str().unwrap_or_default().to_owned();
        let head = match kind(value) {
            "literal" if value["value"].is_null() => return "blank".to_owned(),
            "literal" => return value["value"].to_string(),
            "field_ref" => return format!("{}[{}]", text("entity"), text("name")),
            "measure_ref" => return format!("[{}]", text("name")),
            "conditional" => "if".to_owned(),
            "binary" | "unary" => text("op"),
            "modify" => {
                let mut head = text("name");
                for (mark, key) in [("@", "entity"), ("/", "op")] {
                    if !text(key).is_empty() {
                        head = head + mark + &text(key);
                    }
                }
                head
            }
            _ => text("name"),
        };
        format!("{head}({})", args.join(", "))
    }

    fn typed(text: &str) -> Value {
        let request = json!({"protocol":PROTOCOL,
            "expressions":[{"entity":"Sales","name":"Result","text":text}],
            "measures":["Total","Result"],
            "fields":[["Sales","Amount","decimal"],["Sales","Units","integer"],
                ["Sales","Kind","string"],["Calendar","Day","date"],["Calendar","Month","string"],
                ["Product","Color","string"],["Product","Size","integer"]]});
        compile(&request).unwrap()["results"][0].clone()
    }

    fn check(cases: &[(&str, &str)]) {
        for (text, expected) in cases {
            assert_eq!(shown(&typed(text)), *expected, "{text}");
        }
    }

    fn opaque(cases: &[&str]) {
        for text in cases {
            assert!(typed(text).is_null(), "{text}");
        }
    }

    #[test]
    fn comparisons_treat_blanks_as_the_zero_of_their_type() {
        check(&[
            (
                "IF([Total] = BLANK(), 1, 2)",
                "if(eq(coalesce([Total], 0), 0), 1, 2)",
            ),
            (
                "SUM(Sales[Units]) > 3",
                "gt(coalesce(sum(Sales[Units]), 0), 3)",
            ),
            (
                "3 < SUM(Sales[Units])",
                "gt(coalesce(sum(Sales[Units]), 0), 3)",
            ),
            ("ISBLANK([Total])", "eq([Total], blank)"),
            ("[Total] == 0", "eq([Total], 0)"),
            (
                "CALCULATE([Total], Sales[Amount] < 3)",
                "replace_filter([Total], lt(coalesce(Sales[Amount], 0), 3))",
            ),
            (
                "CALCULATE([Total], Sales[Amount] > 3)",
                "replace_filter([Total], gt(Sales[Amount], 3))",
            ),
            (
                "CALCULATE([Total], Sales[Kind] <> \"\")",
                "replace_filter([Total], ne(coalesce(Sales[Kind], \"\"), \"\"))",
            ),
        ]);
        opaque(&["CALCULATE([Total], Sales[Kind] < \"b\")"]);
        let field = &typed("SUM(Sales[Amount])")["children"][0];
        assert_eq!(field["data_type"], "unknown");
    }

    #[test]
    fn long_sums_grow_linearly_and_stay_blank_only_when_every_term_is() {
        check(&[
            (
                "SUM(Sales[Amount]) + SUM(Sales[Units])",
                "if(eq(coalesce(sum(Sales[Amount]), sum(Sales[Units])), blank), blank, add(coalesce(sum(Sales[Amount]), 0), coalesce(sum(Sales[Units]), 0)))",
            ),
            (
                "SUM(Sales[Amount]) + SUM(Sales[Units]) - 1",
                "sub(add(coalesce(sum(Sales[Amount]), 0), coalesce(sum(Sales[Units]), 0)), 1)",
            ),
            (
                "DIVIDE([Total], SUM(Sales[Units]), 0)",
                "if(eq(coalesce(sum(Sales[Units]), 0), 0), 0, div([Total], sum(Sales[Units])))",
            ),
        ]);
        let size = |count: usize| {
            let terms: Vec<String> = (1..=count)
                .map(|unit| format!("CALCULATE([Total], Sales[Units] = {unit})"))
                .collect();
            count_nodes(&typed(&terms.join(" + "))).unwrap()
        };
        assert_eq!(size(34) - size(17), size(51) - size(34));
    }

    #[test]
    fn text_and_number_functions_keep_exact_results() {
        check(&[
            (
                "\"Units: \" & SUM(Sales[Units])",
                "concat(\"Units: \", coalesce(to_string(to_integer(sum(Sales[Units]))), \"\"))",
            ),
            (
                "\"\" & LEFT(SELECTEDVALUE(Sales[Kind]), 2)",
                "concat(\"\", coalesce(substring(to_string(selected_value(Sales[Kind], blank)), 0, 2), \"\"))",
            ),
            (
                "SUBSTITUTE(\"a b\", \" \", \"-\")",
                "regexp_replace(to_string(\"a b\"), \" \", \"-\")",
            ),
            ("INT(SUM(Sales[Units]))", "sum(Sales[Units])"),
            (
                "TRUNC(SUM(Sales[Amount]))",
                "to_integer(steady(sum(Sales[Amount])))",
            ),
            (
                "INT([Total])",
                "if(lt(steady([Total]), to_integer(steady([Total]))), sub(to_integer(steady([Total])), 1), to_integer(steady([Total])))",
            ),
            (
                "VALUE(MID(\"2.7\", 1, 3))",
                "to_integer(substring(to_string(\"2.7\"), 0, 3))",
            ),
            ("ABS([Total])", "if(lt([Total], 0), neg([Total]), [Total])"),
            ("ROUNDDOWN([Total], 0)", "to_integer(steady([Total]))"),
            (
                "ROUNDUP([Total], 0)",
                "if(lt(steady([Total]), to_integer(steady([Total]))), sub(to_integer(steady([Total])), 1), if(gt(steady([Total]), to_integer(steady([Total]))), add(to_integer(steady([Total])), 1), to_integer(steady([Total]))))",
            ),
            (
                "ROUNDDOWN([Total], -2)",
                "mul(to_integer(steady(div([Total], 100))), 100)",
            ),
            (
                "ROUND([Total], 0)",
                "if(lt([Total], 0), neg(multiple_round(neg([Total]), 1)), multiple_round([Total], 1))",
            ),
            (
                "FORMAT(SUM(Sales[Units]), \"0.00\")",
                "coalesce(concat(to_string(to_integer(sum(Sales[Units]))), \".00\"), \"\")",
            ),
            ("COALESCE([Total], 0)", "coalesce([Total], 0)"),
            (
                "LEFT(SELECTEDVALUE(Sales[Kind]), 2)",
                "substring(to_string(selected_value(Sales[Kind], blank)), 0, 2)",
            ),
            (
                "FORMAT([Total], \"0.00\")",
                "coalesce(fixed_text([Total], 2, 1), \"\")",
            ),
            (
                "FORMAT([Total], \"0.0%\")",
                "coalesce(concat(fixed_text([Total], 1, 100), \"%\"), \"\")",
            ),
        ]);
        opaque(&["\"x\" & [Total]"]);
    }

    #[test]
    fn date_functions_follow_the_calendar() {
        check(&[
            (
                "MAX(Calendar[Day]) - 1",
                "if(eq(max(Calendar[Day]), blank), \"1899-12-29\", date_add(max(Calendar[Day]), \"days\", -1))",
            ),
            ("DATE(2023, 14, 1)", "\"2024-02-01\""),
            ("DATEVALUE(\"12/31/2099\")", "\"2099-12-31\""),
            ("DATEVALUE(\"31/12/2099\")", "\"2099-12-31\""),
            ("DATEVALUE(\"2024-02-01\")", "\"2024-02-01\""),
            (
                "EOMONTH(DATE(2024, 1, 15), 1)",
                "date_add(date_add(date_trunc(\"2024-01-15\", \"month\"), \"months\", 2), \"days\", -1)",
            ),
            ("YEAR(TODAY())", "year(today())"),
            (
                "FORMAT(TODAY(), \"dd/MM/yyyy\")",
                "coalesce(concat(concat(concat(concat(if(lt(day(today()), 10), concat(\"0\", to_string(day(today()))), to_string(day(today()))), \"/\"), if(lt(month(today()), 10), concat(\"0\", to_string(month(today()))), to_string(month(today())))), \"/\"), to_string(year(today()))), \"\")",
            ),
            (
                "DATEDIFF(DATE(2024, 1, 1), TODAY(), DAY)",
                "date_diff(date_trunc(\"2024-01-01\", \"day\"), date_trunc(today(), \"day\"))",
            ),
            (
                "FORMAT(TODAY(), \"yyyy-M\")",
                "coalesce(concat(concat(to_string(year(today())), \"-\"), to_string(month(today()))), \"\")",
            ),
            (
                "DATEDIFF(MIN(Calendar[Day]), TODAY(), DAY)",
                "if(eq(min(Calendar[Day]), blank), blank, date_diff(date_trunc(min(Calendar[Day]), \"day\"), date_trunc(today(), \"day\")))",
            ),
            (
                "DATEDIFF(DATE(MAX(Sales[Units]), MAX(Product[Size]), 1), TODAY(), DAY)",
                "date_diff(date_trunc(date_add(date_add(\"1900-01-01\", \"months\", to_integer(sub(add(mul(if(lt(coalesce(max(Sales[Units]), 0), 1900), unavailable(blank), coalesce(max(Sales[Units]), 0)), 12), coalesce(max(Product[Size]), 0)), 22801))), \"days\", to_integer(sub(1, 1))), \"day\"), date_trunc(today(), \"day\"))",
            ),
        ]);
        opaque(&["FORMAT(TODAY(), \"MMM\")"]);
    }

    #[test]
    fn variables_and_mixed_filters_keep_the_context_they_were_read_in() {
        check(&[
            (
                "/* a */ VAR t = [Total] -- b\nRETURN // c\nCALCULATE(DIVIDE([Total], t), Sales[Kind] = \"a\")",
                "div(replace_filter([Total], eq(Sales[Kind], \"a\")), [Total])",
            ),
            (
                "VAR k = SELECTEDVALUE(Sales[Kind]) RETURN CALCULATE([Total], Sales[Kind] = k)",
                "replace_filter([Total], eq(coalesce(Sales[Kind], \"\"), coalesce(selected_value(Sales[Kind], blank), \"\")))",
            ),
            (
                "CALCULATE([Total], Sales[Kind] = \"a\" || Sales[Units] > 3)",
                "replace_filter([Total], or(eq(Sales[Kind], \"a\"), gt(Sales[Units], 3)))",
            ),
            (
                "CALCULATE([Total], ALL(Calendar), KEEPFILTERS(Sales[Kind] = \"a\"), Product[Color] = \"red\", KEEPFILTERS(Sales[Units] > 3))",
                "remove_filter@Calendar(replace_filter(add_filter@Sales(add_filter@Sales([Total], eq(Sales[Kind], \"a\")), gt(Sales[Units], 3)), eq(Product[Color], \"red\")))",
            ),
            (
                "CALCULATE([Total], ALL(Calendar), Calendar[Day] <= MAX(Calendar[Day]))",
                "reset_filter@Calendar([Total], le(coalesce(Calendar[Day], \"1899-12-30\"), coalesce(max(Calendar[Day]), \"1899-12-30\")))",
            ),
            (
                "CALCULATE([Total], ALLSELECTED(Sales[Kind]))",
                "restore_filter([Total], Sales[Kind])",
            ),
            ("VAR a\u{f1}o = 1 RETURN a\u{f1}o + 1", "add(1, 1)"),
        ]);
        opaque(&[
            "CALCULATE([Total], Sales[Kind] = \"a\" || Product[Color] = \"b\")",
            "CALCULATE([Total], FILTER(ALLSELECTED(Sales), Sales[Units] > 1), Product[Color] = \"b\")",
        ]);
    }

    #[test]
    fn date_periods_reset_the_calendar() {
        check(&[
            (
                "CALCULATE([Total], PREVIOUSMONTH(Calendar[Day]))",
                "reset_filter@Calendar/calendar([Total], and(ge(Calendar[Day], date_add(date_trunc(min(Calendar[Day]), \"month\"), \"months\", -1)), lt(Calendar[Day], date_trunc(min(Calendar[Day]), \"month\"))))",
            ),
            (
                "TOTALMTD([Total], Calendar[Day])",
                "reset_filter@Calendar/calendar([Total], and(ge(Calendar[Day], date_trunc(max(Calendar[Day]), \"month\")), lt(Calendar[Day], date_add(date_trunc(max(Calendar[Day]), \"day\"), \"days\", 1))))",
            ),
            (
                "TOTALYTD([Total], Calendar[Day])",
                "year_to_date([Total], Calendar[Day])",
            ),
        ]);
        for (filter, shape) in [
            ("SAMEPERIODLASTYEAR(Calendar[Day])", "shifted"),
            ("DATEADD(Calendar[Day], -1, MONTH)", "shifted"),
            ("DATEADD(Calendar[Day], -7, DAY)", "contiguous"),
            ("PARALLELPERIOD(Calendar[Day], -1, QUARTER)", "contiguous"),
            ("DATESYTD(Calendar[Day]), ALL(Calendar)", "calendar"),
        ] {
            let result = typed(&format!("CALCULATE([Total], {filter})"));
            assert_eq!(result["op"], shape, "{filter}");
            assert_eq!(result["children"][0]["kind"], "measure_ref", "{filter}");
        }
        let other =
            typed("CALCULATE([Total], DATESYTD(Calendar[Day]), ALL(Product), Sales[Units] = 1)");
        assert_eq!(
            shown(&other["children"][0]),
            "remove_filter@Product/aside(replace_filter([Total], eq(Sales[Units], 1)))"
        );
        opaque(&[
            "CALCULATE([Total], DATESYTD(Calendar[Month]))",
            "CALCULATE([Total], DATEADD(Calendar[Day], [Total], MONTH))",
            "CALCULATE([Total], DATESYTD(Calendar[Day]), ALL())",
            "CALCULATE([Total], REMOVEFILTERS(), ALLSELECTED(Calendar), Product[Size] = MAX(Sales[Units]))",
            "DATEVALUE(\"02/01/2024\")",
            "DATEVALUE(\"2024-02-30\")",
        ]);
    }

    #[test]
    fn tables_are_counted_searched_and_constructed() {
        check(&[
            ("ISFILTERED(Sales[Kind])", "is_filtered(Sales[Kind])"),
            (
                "ISCROSSFILTERED(Sales[Kind])",
                "is_cross_filtered(Sales[Kind])",
            ),
            ("COUNTROWS(ALL(Product))", "remove_filter(sum(1, true))"),
            (
                "COUNTROWS(ALLSELECTED(Sales[Kind]))",
                "all_selected(if(is_blank(sum(1, eq(Sales[Kind], blank))), count_distinct(Sales[Kind]), add(count_distinct(Sales[Kind]), 1)))",
            ),
            (
                "SUMX(FILTER(ALL(Sales), Sales[Units] > 1), Sales[Amount])",
                "remove_filter(sum(Sales[Amount], gt(Sales[Units], 1)))",
            ),
            (
                "LOOKUPVALUE(Product[Size], Product[Color], \"red\")",
                "reset_filter(selected_value(Product[Size], blank), eq(Product[Color], \"red\"))",
            ),
            (
                "MAXX({1, SUM(Sales[Units])}, [Value])",
                "if(or(eq(sum(Sales[Units]), blank), gt(1, sum(Sales[Units]))), 1, sum(Sales[Units]))",
            ),
            (
                "VAR rows = {(1, 2), (3, 4)} RETURN SUMX(rows, [Value1] * [Value2])",
                "add(mul(1, 2), mul(3, 4))",
            ),
            (
                "COUNTROWS(FILTER({5}, [Value] > 1))",
                "if(gt(5, 1), 1, blank)",
            ),
        ]);
    }

    #[test]
    fn iterators_read_rows_and_outer_contexts() {
        check(&[
            (
                "AVERAGEX(VALUES(Sales[Kind]), SUM(Sales[Amount]))",
                "avg_values(outer_context(sum(Sales[Amount])), Sales[Kind])",
            ),
            (
                "VAR whole = [Total] RETURN AVERAGEX(VALUES(Sales[Kind]), DIVIDE([Total], whole))",
                "avg_values(div([Total], outer_context([Total])), Sales[Kind])",
            ),
            (
                "VAR t = [Total] RETURN AVERAGEX(VALUES(Sales[Kind]), CALCULATE([Total], Sales[Units] = t))",
                "avg_values(replace_filter([Total], eq(coalesce(Sales[Units], 0), coalesce(outer_context([Total]), 0))), Sales[Kind])",
            ),
            (
                "VAR start = SUM(Product[Size]) RETURN AVERAGEX(VALUES(Sales[Kind]), VAR y = MAX(Sales[Units]) VAR k = Sales[Kind] RETURN IF(k = \"a\" || y < start, BLANK(), [Total]))",
                "avg_values(if(or(eq(row_value(Sales[Kind]), \"a\"), lt(coalesce(outer_context(max(Sales[Units])), 0), coalesce(outer_context(sum(Product[Size])), 0))), blank, [Total]), Sales[Kind])",
            ),
            (
                "MAXX(SUMMARIZE(Sales, Product[Color]), [Total])",
                "max_values([Total], table_values@Sales(Product[Color]))",
            ),
            (
                "CALCULATE(MINX(VALUES(Sales[Kind]), CALCULATE(SUM(Sales[Amount]))), ALLSELECTED(Sales))",
                "all_selected@Sales(min_values(sum(Sales[Amount]), Sales[Kind]))",
            ),
        ]);
        opaque(&[
            "SUMX(VALUES(Sales[Kind]), SUMX(VALUES(Sales[Kind]), [Total]))",
            "SUMX(VALUES(Sales[Kind]), CALCULATE([Total], FILTER(Sales, Sales[Units] > 1)))",
        ]);
    }

    #[test]
    fn rankings_keep_ties_and_the_iterated_context() {
        check(&[
            (
                "RANKX(ALL(Sales[Kind]), [Total])",
                "rank_values/desc_skip([Total], [Total], table_values/all(Sales[Kind]))",
            ),
            (
                "RANKX(ALLSELECTED(Product[Color], Product[Size]), CALCULATE(SUM(Sales[Amount])), , DESC, Dense) <= 3",
                "le(rank_values/desc_dense(sum(Sales[Amount]), sum(Sales[Amount]), table_values/selected(Product[Color], Product[Size])), 3)",
            ),
            (
                "SUMX(TOPN(3, VALUES(Sales[Kind]), [Total]), [Total])",
                "sum_values([Total], top_values(Sales[Kind], 3, descending([Total])))",
            ),
            (
                "VAR best = TOPN(5, FILTER(ALLSELECTED(Sales[Kind]), NOT ISBLANK([Total])), [Total], ASC) RETURN AVERAGEX(best, [Total])",
                "avg_values([Total], top_values(filter_values(table_values/selected(Sales[Kind]), not(eq([Total], blank))), 5, [Total]))",
            ),
            (
                "COUNTROWS(TOPN(2, VALUES(Sales[Kind]), [Total]))",
                "sum_values(1, top_values(Sales[Kind], 2, descending([Total])))",
            ),
        ]);
        opaque(&[
            "RANKX(ALL(Sales[Kind]), SELECTEDVALUE(Sales[Kind]))",
            "SUMX(TOPN(3, VALUES(Sales[Kind])), [Total])",
        ]);
    }

    #[test]
    fn active_filter_texts_are_joined_in_order() {
        let list = r#"join_values(coalesce(row_value(Sales[Kind]), ""), table_values/selected(Sales[Kind]), ", ", row_value(Sales[Kind]))"#;
        let kind = format!(
            r#"if(is_filtered(Sales[Kind]), concat("Kind: ", coalesce({list}, "")), blank)"#
        );
        let color = r#"if(is_filtered(Product[Color]), "Color", blank)"#;
        let part = |cell: &str| {
            format!(r#"if(not(eq({cell}, blank)), concat("; ", coalesce({cell}, "")), "")"#)
        };
        let whole = format!(
            r#"if(or(not(eq({kind}, blank)), not(eq({color}, blank))), substring(concat({}, {}), 2, 2147483647), blank)"#,
            part(&kind),
            part(color)
        );
        let chosen = |field: &str| {
            format!("if(is_filtered({field}), selected_value({field}, blank), blank)")
        };
        let (first, second) = (chosen("Sales[Kind]"), chosen("Product[Color]"));
        let chain =
            format!(r#"concat(concat(coalesce({first}, ""), " "), coalesce({second}, ""))"#);
        let bare = format!(
            r#"if(eq(coalesce(if(ne({first}, blank), 1, blank), if(ne({second}, blank), 1, blank)), blank), blank, concat(coalesce({first}, ""), coalesce({second}, "")))"#
        );
        check(&[
            (
                "CONCATENATEX(VALUES(Sales[Kind]), Sales[Kind], \",\")",
                r#"join_values(coalesce(row_value(Sales[Kind]), ""), Sales[Kind], ",")"#,
            ),
            (
                "CONCATENATEX(VALUES(Sales[Units]), \"n\" & Sales[Units], \",\", Sales[Units], DESC)",
                r#"join_values(concat("n", coalesce(to_string(to_integer(row_value(Sales[Units]))), "")), Sales[Units], ",", descending(row_value(Sales[Units])))"#,
            ),
            (
                "CONCATENATEX(FILTER({IF(ISFILTERED(Sales[Kind]), \"Kind: \" & CONCATENATEX(ALLSELECTED(Sales[Kind]), Sales[Kind], \", \", Sales[Kind], ASC), BLANK()), IF(ISFILTERED(Product[Color]), \"Color\", BLANK())}, NOT ISBLANK([Value])), [Value], \"; \")",
                whole.as_str(),
            ),
            (
                "VAR a = IF(ISFILTERED(Sales[Kind]), SELECTEDVALUE(Sales[Kind])) VAR b = IF(ISFILTERED(Product[Color]), SELECTEDVALUE(Product[Color])) RETURN a & \" \" & b",
                chain.as_str(),
            ),
            (
                "VAR a = IF(ISFILTERED(Sales[Kind]), SELECTEDVALUE(Sales[Kind])) VAR b = IF(ISFILTERED(Product[Color]), SELECTEDVALUE(Product[Color])) RETURN a & b",
                bare.as_str(),
            ),
            (
                "COUNTROWS(ALLSELECTED(Sales[Kind])) < COUNTROWS(ALL(Sales[Kind]))",
                "lt(coalesce(all_selected(if(is_blank(sum(1, eq(Sales[Kind], blank))), count_distinct(Sales[Kind]), add(count_distinct(Sales[Kind]), 1))), 0), coalesce(remove_filter(if(is_blank(sum(1, eq(Sales[Kind], blank))), count_distinct(Sales[Kind]), add(count_distinct(Sales[Kind]), 1))), 0))",
            ),
        ]);
        opaque(&["CONCATENATEX(VALUES(Sales[Kind]), Sales[Kind], [Total])"]);
    }

    #[test]
    fn constructed_rows_are_selected_by_position() {
        let order = "coalesce(reset_filter(selected_value(Product[Size], blank), eq(Product[Color], selected_value(Product[Color], blank))), 0)";
        let running = format!(
            "total(if(ge({order}, 1), sum(Sales[Amount]), blank), if(ge({order}, 2), sum(Sales[Units]), blank))"
        );
        check(&[
            (
                "VAR sel = SELECTEDVALUE(Product[Color]) VAR ord = LOOKUPVALUE(Product[Size], Product[Color], sel) VAR tbl = {(\"a\", 1, SUM(Sales[Amount])), (\"b\", 2, SUM(Sales[Units]))} RETURN SUMX(FILTER(tbl, [Value2] <= ord), [Value3])",
                running.as_str(),
            ),
            (
                "VAR sel = SELECTEDVALUE(Product[Color]) RETURN SUMX(FILTER({(\"a\", SUM(Sales[Units])), (\"b\", 2)}, [Value1] = sel), [Value2])",
                "total(if(eq(selected_value(Product[Color], blank), \"a\"), sum(Sales[Units]), blank), if(eq(selected_value(Product[Color], blank), \"b\"), 2, blank))",
            ),
        ]);
        let rows: Vec<String> = (1..=16)
            .map(|row| format!("(\"r{row}\", {row}, DIVIDE(SUM(Sales[Units]), whole, 0))"))
            .collect();
        let long = typed(&format!(
            "VAR whole = [Total] VAR sel = SELECTEDVALUE(Product[Color]) VAR ord = LOOKUPVALUE(Product[Size], Product[Color], sel) VAR tbl = {{{}}} RETURN SUMX(FILTER(tbl, [Value2] <= ord), [Value3])",
            rows.join(", ")
        ));
        assert_eq!(children(&long).len(), 16);
    }

    #[test]
    fn rounded_and_counted_forms_are_exact() {
        check(&[
            (
                "ROUND([Total], 1) = ROUND(SUM(Sales[Amount]), 1)",
                "eq(coalesce(round([Total], 1), 0), coalesce(round(sum(Sales[Amount]), 1), 0))",
            ),
            (
                "INT(ISFILTERED(Sales[Kind]))",
                "if(is_filtered(Sales[Kind]), 1, 0)",
            ),
            (
                "CALCULATE(DISTINCTCOUNT(Sales[Kind]), Sales[Units] = 1, ALL(Sales[Units]), ALL(Product))",
                "remove_filter@Product(remove_filter(replace_filter(if(is_blank(sum(1, eq(Sales[Kind], blank))), count_distinct(Sales[Kind]), add(count_distinct(Sales[Kind]), 1)), eq(Sales[Units], 1)), Sales[Units]))",
            ),
            (
                "CALCULATE(MAX(Sales[Units]), REMOVEFILTERS(Sales), KEEPFILTERS(NOT ISBLANK(Sales[Kind])))",
                "remove_filter@Sales(max(Sales[Units], not(eq(Sales[Kind], blank))))",
            ),
        ]);
        assert_eq!(typed("ROUND([Total], 1)")["op"], "away");
        assert_eq!(typed("VALUE(MID(\"2.7\", 1, 3))")["op"], "exact");
        assert_eq!(typed("TRUNC([Total])")["op"], "");
        opaque(&["ROUND([Total], 20)", "ROUND([Total], [Total])"]);
    }

    #[test]
    fn known_measure_types_and_text_equality_are_shared() {
        let request = json!({"protocol":PROTOCOL,
            "expressions":[
                {"entity":"Sales","name":"Shown","text":"\"x: \" & [Label]"},
                {"entity":"Sales","name":"Again","text":"[Shown] & \"!\""},
                {"entity":"Sales","name":"Wrong","text":"[Shown] + 1"}],
            "measures":["Shown","Again","Wrong",["Label","Sales",{"kind":"agg","name":"max","children":[
                {"kind":"field_ref","entity":"Sales","name":"Kind","children":[]}]}]],
            "fields":[["Sales","Kind","string"]]});
        let results = compile(&request).unwrap()["results"].take();
        assert_eq!(
            shown(&results[0]),
            r#"concat("x: ", coalesce([Label], ""))"#
        );
        assert_eq!(shown(&results[1]), r#"concat(coalesce([Shown], ""), "!")"#);
        assert!(results[2].is_null());
        let marked = |text: &str| {
            typed(text)["children"][1]["data_type"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(marked("CALCULATE([Total], Sales[Kind] = \"a\")"), "string");
        assert_eq!(marked("CALCULATE([Total], Sales[Kind] = \"1\")"), "unknown");
    }

    const PLACE: &str = "coalesce(reset_filter(selected_value(Product[Size], blank), eq(Product[Color], selected_value(Product[Color], blank))), 0)";
    const LOOKUP: &str = "VAR sel = SELECTEDVALUE(Product[Color]) VAR ord = LOOKUPVALUE(Product[Size], Product[Color], sel) ";

    #[test]
    fn added_columns_name_constructed_cells_before_measures() {
        let running = format!(
            "total(if(ge({PLACE}, 1), sum(Sales[Amount]), blank), if(ge({PLACE}, 2), sum(Sales[Units]), blank))"
        );
        let summed = format!(
            "{LOOKUP}VAR t = {{(\"a\", 1, SUM(Sales[Amount])), (\"b\", 2, SUM(Sales[Units]))}} RETURN SUMX(FILTER(ADDCOLUMNS(t, \"Pos\", [Value2], \"Total\", [Value3]), [Pos] <= ord), [Total])"
        );
        let first =
            r#"if(eq(selected_value(Product[Color], blank), "a"), sum(Sales[Units]), blank)"#;
        let second = r#"if(eq(selected_value(Product[Color], blank), "b"), 2, blank)"#;
        let highest =
            format!("if(or(eq({second}, blank), gt({first}, {second})), {first}, {second})");
        let table =
            "ADDCOLUMNS({(\"a\", 1), (\"b\", 2), (\"c\", SUM(Sales[Units]))}, \"Total\", [Value2])";
        let lowest = format!("MINX({table}, [Total])");
        let mean = format!("AVERAGEX({table}, [Total])");
        let count = format!("COUNTROWS(FILTER({table}, [Total] > 1))");
        check(&[
            (summed.as_str(), running.as_str()),
            (
                "VAR sel = SELECTEDVALUE(Product[Color]) RETURN MAXX(FILTER(ADDCOLUMNS({(\"a\", SUM(Sales[Units])), (\"b\", 2)}, \"Label\", [Value1], \"Total\", [Value2]), [Label] = sel), [Total])",
                highest.as_str(),
            ),
            (lowest.as_str(), "smallest(1, 2, sum(Sales[Units]))"),
            (mean.as_str(), "mean(1, 2, sum(Sales[Units]))"),
            (
                count.as_str(),
                "total(if(gt(1, 1), 1, blank), if(gt(2, 1), 1, blank), if(gt(coalesce(sum(Sales[Units]), 0), 1), 1, blank))",
            ),
            (
                "CONCATENATEX(ADDCOLUMNS({(\"a\", 2), (\"b\", 1)}, \"Pos\", [Value2]), [Value1], \"-\", [Pos], ASC)",
                r#"substring(concat(concat("-", "b"), concat("-", "a")), 1, 2147483647)"#,
            ),
            (
                "SUMX(TOPN(1, ADDCOLUMNS({(\"a\", 1), (\"b\", SUM(Sales[Units]))}, \"Total\", [Value2]), [Total]), [Total])",
                "total(if(le(rank_listed/desc(1, 1, sum(Sales[Units])), 1), 1, blank), if(le(rank_listed/desc(sum(Sales[Units]), 1, sum(Sales[Units])), 1), sum(Sales[Units]), blank))",
            ),
        ]);
        opaque(&[
            "SUMX(ADDCOLUMNS({(\"a\", 1)}, \"Value1\", [Value2]), [Value1])",
            "SUMX(TOPN(1, FILTER({1, 2}, [Value] > SUM(Sales[Units])), [Value]), [Value])",
            "SUMX(ADDCOLUMNS({(\"a\", 1)}, \"Pos\", [Value2]), [Other])",
        ]);
    }

    #[test]
    fn long_constructed_tables_with_added_columns_fit_the_budget() {
        let rows: Vec<String> = (1..=20)
            .map(|row| format!("(\"r{row}\", {row}, DIVIDE(SUM(Sales[Units]), whole, 0))"))
            .collect();
        let table = format!(
            "{LOOKUP}VAR whole = SUM(Sales[Amount]) VAR t = {{{}}} ",
            rows.join(", ")
        );
        let running = typed(&format!(
            "{table}VAR acc = SUMX(FILTER(ADDCOLUMNS(t, \"Pos\", [Value2], \"Amount\", [Value3]), [Pos] <= ord), [Amount]) RETURN IF(ISBLANK(sel), whole, acc)"
        ));
        assert_eq!(running["children"][2]["name"], "total");
        assert_eq!(children(&running["children"][2]).len(), 20);
        let single = typed(&format!(
            "{table}VAR one = MAXX(FILTER(ADDCOLUMNS(t, \"Label\", [Value1], \"Amount\", [Value3]), [Label] = sel), [Amount]) RETURN IF(ISBLANK(sel), whole, one)"
        ));
        assert_eq!(single["children"][2]["name"], "largest");
        assert_eq!(children(&single["children"][2]).len(), 20);
    }

    #[test]
    fn joined_texts_are_cleaned_with_computed_lengths() {
        let selected = "selected_value(Sales[Kind], blank)";
        let kind = format!(
            r#"if(is_filtered(Sales[Kind]), concat("Kind: ", coalesce({selected}, "")), blank)"#
        );
        let color = r#"if(is_filtered(Product[Color]), "Color", blank)"#;
        let text = format!(
            r#"substring(concat(concat("\n", coalesce({kind}, "")), concat("\n", coalesce({color}, ""))), 1, 2147483647)"#
        );
        let clean = format!(
            r#"if(eq(substring(to_string({text}), 0, 1), "\n"), if(lt(length(to_string({text})), 1), unavailable(blank), substring(to_string({text}), 1, 2147483647)), {text})"#
        );
        let shown = format!(r#"if(eq({clean}, ""), "No filters", {clean})"#);
        let left = format!(
            "if(lt(coalesce(sum(Sales[Units]), 0), 0), unavailable(blank), substring(to_string({selected}), 0, coalesce(sum(Sales[Units]), 0)))"
        );
        check(&[
            (
                "VAR txt = CONCATENATEX({IF(ISFILTERED(Sales[Kind]), \"Kind: \" & SELECTEDVALUE(Sales[Kind]), BLANK()), IF(ISFILTERED(Product[Color]), \"Color\", BLANK())}, [Value], UNICHAR(10)) VAR clean = IF(LEFT(txt, 1) = UNICHAR(10), RIGHT(txt, LEN(txt) - 1), txt) RETURN IF(clean = \"\", \"No filters\", clean)",
                shown.as_str(),
            ),
            (
                "LEFT(SELECTEDVALUE(Sales[Kind]), SUM(Sales[Units]))",
                left.as_str(),
            ),
            (
                "RIGHT(\"abc\", 2)",
                r#"substring(to_string("abc"), if(lt(length(to_string("abc")), 2), 0, sub(length(to_string("abc")), 2)), 2147483647)"#,
            ),
            (
                "MID(\"abc\", LEN(\"ab\"), 1)",
                r#"if(lt(length(to_string("ab")), 1), unavailable(blank), substring(to_string("abc"), sub(length(to_string("ab")), 1), 1))"#,
            ),
        ]);
        opaque(&["LEFT(\"abc\", SUM(Sales[Amount]))", "LEFT(\"abc\", -1)"]);
    }

    #[test]
    fn predicates_order_constructed_texts_and_keep_blank_items() {
        let selected = "selected_value(Sales[Kind], blank)";
        let cell = format!(
            r#"if(not(eq({selected}, blank)), concat("X: ", coalesce({selected}, "")), blank)"#
        );
        let filled = format!(r#"ne(coalesce({cell}, ""), "")"#);
        let part = |test: &str, text: &str| format!(r#"if({test}, concat(", ", {text}), "")"#);
        let shown = format!(r#"coalesce({cell}, "")"#);
        let other = r#"ne("b", "")"#;
        let joined = |tests: [String; 2]| {
            let [first, second] = tests;
            format!(
                "concat({}, {})",
                part(&first, &shown),
                part(&second, r#""b""#)
            )
        };
        let before = joined([format!("not({filled})"), format!("not({other})")]);
        let after = joined([filled.clone(), other.to_owned()]);
        let expected = format!("substring(concat({before}, {after}), 2, 2147483647)");
        check(&[(
            "VAR v = SELECTEDVALUE(Sales[Kind]) RETURN CONCATENATEX({IF(NOT(ISBLANK(v)), \"X: \" & v, BLANK()), \"b\"}, [Value], \", \", [Value] <> BLANK())",
            expected.as_str(),
        )]);
        for test in [
            "ISFILTERED(Sales[Kind]) && DISTINCTCOUNT(Sales[Kind]) = 1",
            "COUNTROWS(ALLSELECTED(Sales[Kind])) < COUNTROWS(ALL(Sales[Kind]))",
        ] {
            let text = format!(
                "CONCATENATEX({{IF({test}, \"X: \" & SELECTEDVALUE(Sales[Kind]), BLANK()), \"b\"}}, [Value], \", \", [Value] <> BLANK())"
            );
            assert_eq!(typed(&text)["name"], "substring", "{test}");
        }
        opaque(&["CONCATENATEX({\"b\", \"a\"}, [Value], \", \", [Value])"]);
    }

    #[test]
    fn numeric_date_patterns_are_spelled_out() {
        let day = "max(Calendar[Day])";
        let plain = |part: &str| format!("to_string({part}({day}))");
        let padded = |part: &str| {
            format!(
                r#"if(lt({part}({day}), 10), concat("0", {0}), {0})"#,
                plain(part)
            )
        };
        let joined = |parts: &[String]| {
            let text = parts
                .iter()
                .cloned()
                .reduce(|a, b| format!("concat({a}, {b})"));
            format!(r#"coalesce({}, "")"#, text.unwrap())
        };
        let fixed = |text: &str| format!("\"{text}\"");
        let month = joined(&[plain("year"), fixed("-"), padded("month")]);
        let full = joined(&[
            padded("day"),
            fixed("/"),
            padded("month"),
            fixed("/"),
            format!("substring({}, 2, 2)", plain("year")),
            fixed(" "),
            padded("hour"),
            fixed(":"),
            padded("minute"),
            fixed(":"),
            padded("second"),
        ]);
        let short = joined(&[plain("day"), fixed("."), plain("month")]);
        let clock = joined(&[padded("minute"), fixed(":"), padded("second")]);
        check(&[
            ("FORMAT(MAX(Calendar[Day]), \"yyyy-MM\")", month.as_str()),
            ("FORMAT(MAX(Calendar[Day]), \"yyyy-mm\")", month.as_str()),
            (
                "FORMAT(MAX(Calendar[Day]), \"dd/MM/yy HH:mm:ss\")",
                full.as_str(),
            ),
            ("FORMAT(MAX(Calendar[Day]), \"d.M\")", short.as_str()),
            ("FORMAT(MAX(Calendar[Day]), \"mm:ss\")", clock.as_str()),
        ]);
        opaque(&[
            "FORMAT(MAX(Calendar[Day]), \"MMM yyyy\")",
            "FORMAT(MAX(Calendar[Day]), \"dddd\")",
            "FORMAT(MAX(Calendar[Day]), \"HH:MM\")",
            "FORMAT(MAX(Calendar[Day]), \"d\")",
        ]);
    }

    #[test]
    fn a_measure_may_be_named_with_its_own_table() {
        let request = json!({"protocol":PROTOCOL,
            "expressions":[
                {"entity":"Sales","name":"Short","text":"'Online Sales'[total]/10000"},
                {"entity":"Sales","name":"Other","text":"Sales[Total]/10000"},
                {"entity":"Sales","name":"Column","text":"SUM('Online Sales'[Amount])"},
                {"entity":"Sales","name":"Plain","text":"'Online Sales'[Unknown]/10000"}],
            "measures":["Short","Other","Column","Plain",["Total","Online Sales",{"kind":"agg","name":"sum","children":[
                {"kind":"field_ref","entity":"Online Sales","name":"Amount","children":[]}]}]],
            "fields":[["Online Sales","Amount","decimal"],["Sales","Kind","string"]]});
        let results = compile(&request).unwrap()["results"].take();
        assert_eq!(shown(&results[0]), "div([Total], 10000)");
        assert!(results[1].is_null());
        assert_eq!(shown(&results[2]), "sum(Online Sales[Amount])");
        assert!(results[3].is_null());
    }

    #[test]
    fn a_date_reads_the_calendar_it_is_linked_to() {
        let shown_with = |calendars: Option<Value>| {
            let mut request = json!({"protocol":PROTOCOL,
                "expressions":[{"entity":"Sales","name":"Result","text":"MAX(Sales[Ordered].[Year])"}],
                "measures":["Result"],
                "fields":[["Sales","Ordered","date"],["LocalDateTable_a","Year","integer"],
                    ["LocalDateTable_b","Year","integer"]]});
            if let Some(calendars) = calendars {
                request["calendars"] = calendars;
            }
            compile(&request).map(|mut answer| {
                let result = answer["results"][0].take();
                (!result.is_null()).then(|| shown(&result))
            })
        };
        assert_eq!(
            shown_with(Some(json!([["Sales", "Ordered", "LocalDateTable_b"]]))),
            Ok(Some("max(LocalDateTable_b[Year])".to_owned()))
        );
        assert_eq!(
            shown_with(Some(json!([["Sales", "Shipped", "LocalDateTable_b"]]))),
            Ok(None)
        );
        assert_eq!(shown_with(None), Ok(None));
        assert_eq!(shown_with(Some(json!([["Sales", "Ordered"]]))), Err(()));
    }

    #[test]
    fn month_names_follow_the_language_of_the_model() {
        let shown_in = |culture: Option<&str>, text: &str| {
            let mut request = json!({"protocol":PROTOCOL,
                "expressions":[{"entity":"Sales","name":"Result","text":text}],
                "measures":["Result"], "fields":[["Calendar","Day","date"]]});
            if let Some(culture) = culture {
                request["culture"] = json!(culture);
            }
            let result = compile(&request).unwrap()["results"][0].clone();
            (!result.is_null()).then(|| shown(&result))
        };
        let short = r#"FORMAT(EOMONTH(MAX(Calendar[Day]), -1), "yyyy-mmm")"#;
        let long = r#"FORMAT(MAX(Calendar[Day]), "MMMM")"#;
        for culture in ["en-US", "en", "EN-gb"] {
            let result = shown_in(Some(culture), short).unwrap();
            assert!(
                result.contains(
                    r#"substring("JanFebMarAprMayJunJulAugSepOctNovDec", mul(sub(month("#
                ),
                "{result}"
            );
        }
        assert_eq!(
            shown_in(Some("en-US"), long).unwrap(),
            r#"coalesce(regexp_replace(substring("January  February March    April    May      June     July     August   SeptemberOctober  November December ", mul(sub(month(max(Calendar[Day])), 1), 9), 9), " +$", ""), "")"#
        );
        for culture in [None, Some("pl-PL"), Some("enm"), Some("")] {
            assert_eq!(shown_in(culture, short), None, "{culture:?}");
            assert_eq!(shown_in(culture, long), None, "{culture:?}");
        }
        for (culture, months) in [
            ("es-ES", "enefebmarabrmayjunjulagosepoctnovdic"),
            ("pt-BR", "janfevmarabrmaijunjulagosetoutnovdez"),
        ] {
            let result = shown_in(Some(culture), short).unwrap();
            assert!(result.contains(months), "{result}");
        }
        assert_eq!(shown_in(Some("es-CL"), short), None);
        let day = shown_in(Some("es-CL"), r#"FORMAT(MAX(Calendar[Day]), "dddd")"#).unwrap();
        assert!(
            day.contains("lunes    martes   miércolesjueves   "),
            "{day}"
        );
        let short_day = r#"FORMAT(MAX(Calendar[Day]), "ddd")"#;
        assert_eq!(shown_in(Some("es-ES"), short_day), None);
    }

    #[test]
    fn formatted_numbers_use_the_separators_of_the_model() {
        let shown_in = |culture: Option<&str>, text: &str| {
            let mut request = json!({"protocol":PROTOCOL,
                "expressions":[{"entity":"Sales","name":"Result","text":text}],
                "measures":["Result"],
                "fields":[["Sales","Amount","decimal"],["Sales","Units","integer"]]});
            if let Some(culture) = culture {
                request["culture"] = json!(culture);
            }
            shown(&compile(&request).unwrap()["results"][0])
        };
        let split = |given: &str, group: char| {
            (0..6).fold(given.to_owned(), |text, _| {
                format!(r#"regexp_replace({text}, "^(-?\\d+)(\\d{{3}})", "\\1{group}\\2")"#)
            })
        };
        let amount = |scale: usize, factor: usize| {
            format!("fixed_text(sum(Sales[Amount]), {scale}, {factor})")
        };
        let swapped = |text: &str| format!(r#"regexp_replace({text}, "\\.", ",")"#);
        let units = "to_string(to_integer(sum(Sales[Units])))";
        let grouped = r##"FORMAT(SUM(Sales[Amount]), "#,0.00")"##;
        for (cultures, group) in [
            (["es-ES", "ES-cl", "de", "pt-BR"], '.'),
            (["pl-PL", "de-AT", "pt-PT", "es-CR"], '\u{a0}'),
            (["fr", "fr-FR", "FR-fr", "Fr"], '\u{202f}'),
        ] {
            for culture in cultures {
                assert_eq!(
                    shown_in(Some(culture), grouped),
                    format!(r#"coalesce({}, "")"#, split(&swapped(&amount(2, 1)), group)),
                    "{culture}"
                );
            }
        }
        let spanish = Some("es-ES");
        assert_eq!(
            shown_in(spanish, r##"FORMAT(SUM(Sales[Units]), "#,0.00")"##),
            format!(r#"coalesce(concat({}, ",00"), "")"#, split(units, '.'))
        );
        assert_eq!(
            shown_in(spanish, r#"FORMAT(SUM(Sales[Amount]), "0.0%")"#),
            format!(r#"coalesce(concat({}, "%"), "")"#, swapped(&amount(1, 100)))
        );
        assert_eq!(
            shown_in(spanish, r#"FORMAT(SUM(Sales[Amount]), "0")"#),
            format!(r#"coalesce({}, "")"#, amount(0, 1))
        );
        for culture in [
            None,
            Some(""),
            Some("en-US"),
            Some("es-MX"),
            Some("de-CH"),
            Some("fr-BE"),
            Some("es-ZZ"),
        ] {
            assert_eq!(
                shown_in(culture, grouped),
                format!(r#"coalesce({}, "")"#, split(&amount(2, 1), ',')),
                "{culture:?}"
            );
        }
    }

    #[test]
    fn types_are_learned_through_long_chains_and_never_left_stale() {
        let request = json!({"protocol":PROTOCOL,
            "expressions":[
                {"entity":"Sales","name":"Direct","text":"IF([L2] = BLANK(), 1, 2)"},
                {"entity":"Sales","name":"Through","text":"IF([Alias] = BLANK(), 1, 2)"},
                {"entity":"Sales","name":"L2","text":"[L3]"},
                {"entity":"Sales","name":"L3","text":"[L4]"},
                {"entity":"Sales","name":"L4","text":"[L5]"},
                {"entity":"Sales","name":"L5","text":"SELECTEDVALUE(Sales[Kind])"}],
            "measures":["Direct","Through","L2","L3","L4","L5",
                ["Alias","Sales",{"kind":"measure_ref","name":"L2"}]],
            "fields":[["Sales","Kind","string"]]});
        let expected = [
            r#"if(eq(coalesce([L2], ""), ""), 1, 2)"#,
            r#"if(eq(coalesce([Alias], ""), ""), 1, 2)"#,
        ];
        let complete = compile(&request).unwrap();
        for (index, text) in expected.iter().enumerate() {
            assert_eq!(shown(&complete["results"][index]), *text);
        }
        let mut cleared = 0;
        for room in 0..REQUEST_WORK {
            let Ok(answer) =
                compile_after(&request, REQUEST_WORK - room, Instant::now() + DEADLINE)
            else {
                continue;
            };
            for (index, text) in expected.iter().enumerate() {
                let result = &answer["results"][index];
                if result.is_null() {
                    cleared += 1;
                } else {
                    assert_eq!(shown(result), *text, "{room}");
                }
            }
            if answer == complete {
                break;
            }
        }
        assert!(cleared > 0);
    }

    #[test]
    fn grouped_rows_with_added_columns_are_ranked_and_searched() {
        let outer = |value: &str| format!("outer_context(selected_value({value}, blank))");
        let (color, kind) = (outer("Product[Color]"), outer("Sales[Kind]"));
        let rows = format!(
            r#"filter_values(table_values@Sales/selected(Sales[Kind], Product[Color]), or(eq({color}, blank), eq(coalesce(row_value(Product[Color]), ""), coalesce({color}, ""))))"#
        );
        let top = format!("top_values({rows}, 5, descending(sum(Sales[Amount])))");
        let found = format!(
            r#"filter_values({top}, eq(coalesce(row_value(Sales[Kind]), ""), coalesce({kind}, "")))"#
        );
        let given = "VAR a = SELECTEDVALUE(Product[Color]) VAR cur = SELECTEDVALUE(Sales[Kind]) VAR r = ADDCOLUMNS(FILTER(SUMMARIZE(ALLSELECTED(Sales), Sales[Kind], Product[Color]), (ISBLANK(a) || [Color] = a)), \"@v\", CALCULATE(SUM(Sales[Amount]))) VAR best = TOPN(5, r, [@v], DESC) RETURN ";
        let empty = format!(
            "{given}IF(ISEMPTY(FILTER(best, Sales[Kind] = cur)), BLANK(), MAXX(best, [@v]))"
        );
        let counted = format!("{given}COUNTROWS(FILTER(best, Sales[Kind] = cur)) > 0");
        let tested = format!(
            "if(eq(coalesce(sum_values(1, {found}), 0), 0), blank, max_values(sum(Sales[Amount]), {top}))"
        );
        let positive = format!("gt(coalesce(sum_values(1, {found}), 0), 0)");
        check(&[
            (empty.as_str(), tested.as_str()),
            (counted.as_str(), positive.as_str()),
            (
                "MAXX(ADDCOLUMNS(VALUES(Sales[Kind]), \"x\", [Total]), [x])",
                "max_values([Total], Sales[Kind])",
            ),
        ]);
        opaque(&[
            "MAXX(ADDCOLUMNS(Sales, \"x\", Sales[Units]), [x])",
            "MAXX(ADDCOLUMNS(VALUES(Sales[Kind]), \"Kind\", [Total]), [Kind])",
        ]);
    }

    fn leveled(text: &str, more: &[Value]) -> Value {
        let mut fields = vec![
            json!(["Sales", "Day", "date"]),
            json!(["Sales", "Kind", "string"]),
            json!(["LocalDateTable_1", "Date", "date"]),
            json!(["LocalDateTable_1", "Month", "string"]),
        ];
        fields.extend_from_slice(more);
        let request = json!({"protocol":PROTOCOL,
            "expressions":[{"entity":"Sales","name":"Result","text":text}],
            "measures":["Total","Result"],"fields":fields});
        compile(&request).unwrap()["results"][0].clone()
    }

    #[test]
    fn dimension_values_are_counted_through_the_rows_of_a_fact_table() {
        check(&[
            (
                "CALCULATE(DISTINCTCOUNT(Product[Color]), Sales)",
                "if(eq(sum(1, true), blank), blank, sum_values(1, table_values@Sales(Product[Color])))",
            ),
            (
                "CALCULATE(DISTINCTCOUNT(Sales[Kind]), Sales)",
                "if(is_blank(sum(1, eq(Sales[Kind], blank))), count_distinct(Sales[Kind]), add(count_distinct(Sales[Kind]), 1))",
            ),
        ]);
        opaque(&[
            "CALCULATE(SUM(Product[Size]), Sales)",
            "CALCULATE([Total], Sales)",
            r#"CALCULATE(DISTINCTCOUNT(Product[Color]), Sales, Calendar[Month] = "a")"#,
            "SUMX(VALUES(Calendar[Month]), CALCULATE(DISTINCTCOUNT(Product[Color]), Sales))",
        ]);
    }

    #[test]
    fn levels_of_an_automatic_date_read_its_only_hidden_table() {
        assert_eq!(
            shown(&leveled("CALCULATE([Total], ALL(Sales[Day].[Month]))", &[])),
            "remove_filter([Total], LocalDateTable_1[Month])"
        );
        assert_eq!(
            shown(&leveled(
                r#"IF(ISFILTERED(Sales[Day]), ERROR("no"), CALCULATE([Total], DATESYTD('Sales'[Day].[Date])))"#,
                &[]
            )),
            r#"if(is_filtered(Sales[Day]), unavailable(blank), reset_filter@LocalDateTable_1/calendar([Total], and(ge(LocalDateTable_1[Date], date_trunc(max(LocalDateTable_1[Date]), "year")), lt(LocalDateTable_1[Date], date_add(date_trunc(max(LocalDateTable_1[Date]), "day"), "days", 1)))))"#
        );
        assert_eq!(
            leveled(
                "CALCULATE([Total], ALL(Sales[Day].[Month]))",
                &[json!(["LocalDateTable_2", "Month", "string"])]
            ),
            Value::Null
        );
        assert_eq!(
            leveled("CALCULATE([Total], ALL(Sales[Kind].[Month]))", &[]),
            Value::Null
        );
        assert_eq!(
            leveled("CALCULATE([Total], ALL(Sales[Day].[Week]))", &[]),
            Value::Null
        );
    }

    #[test]
    fn a_deliberate_failure_is_only_a_branch() {
        check(&[(
            r#"IF([Total] > 1, ERROR("no"), 2)"#,
            "if(gt(coalesce([Total], 0), 1), unavailable(blank), 2)",
        )]);
        opaque(&[r#"ERROR("no")"#, r#"[Total] + ERROR("no")"#]);
    }

    #[test]
    fn a_measure_is_grouped_over_cleared_and_filtered_rows() {
        check(&[(
            r#"VAR last = MAX(Sales[Units]) VAR t = SUMMARIZE(FILTER(ALL(Product), Product[Size] <= last), Product[Color], "x", [Total]) RETURN AVERAGEX(t, [x])"#,
            "avg_values(reset_filter@Product([Total], and(le(coalesce(Product[Size], 0), coalesce(outer_context(max(Sales[Units])), 0)), eq(Product[Color], row_value(Product[Color])))), filter_values(table_values/all(Product[Color]), gt(reset_filter(if(is_blank(sum(1, eq(Product[Color], blank))), count_distinct(Product[Color]), add(count_distinct(Product[Color]), 1)), and(le(coalesce(Product[Size], 0), coalesce(outer_context(max(Sales[Units])), 0)), eq(Product[Color], row_value(Product[Color])))), 0)))",
        )]);
        opaque(&[
            r#"VAR t = SUMMARIZE(FILTER(Product, Product[Size] <= 3), Product[Color], "x", [Total]) RETURN AVERAGEX(t, [x])"#,
            r#"VAR t = SUMMARIZE(FILTER(ALL(Product), Product[Size] <= 3), Sales[Kind], "x", [Total]) RETURN AVERAGEX(t, [x])"#,
            r#"VAR t = SUMMARIZE(FILTER(ALL(Product), Product[Size] <= 3), Product[Color], "x", [Total] + 1) RETURN AVERAGEX(t, [x])"#,
            r#"VAR t = SUMMARIZE(FILTER(ALL(Product), Product[Size] <= 3), Product[Color], "Color", [Total]) RETURN AVERAGEX(t, [Color])"#,
        ]);
    }

    #[test]
    fn the_last_value_with_a_result_becomes_a_filter() {
        check(&[
            (
                "VAR last = LASTNONBLANK(Product[Size], [Total]) RETURN CALCULATE(SUM(Sales[Amount]), last)",
                "replace_filter(sum(Sales[Amount]), if(eq(max_values(if(eq([Total], blank), blank, row_value(Product[Size])), Product[Size]), blank), if(eq(sum_values(if(eq([Total], blank), blank, 1), Product[Size]), blank), false, unavailable(blank)), eq(Product[Size], max_values(if(eq([Total], blank), blank, row_value(Product[Size])), Product[Size]))))",
            ),
            (
                "CALCULATE(SUM(Sales[Amount]), LASTNONBLANK(ALL(Product[Size]), [Total]))",
                "replace_filter(sum(Sales[Amount]), if(eq(max_values(if(eq([Total], blank), blank, row_value(Product[Size])), table_values/all(Product[Size])), blank), if(eq(sum_values(if(eq([Total], blank), blank, 1), table_values/all(Product[Size])), blank), false, unavailable(blank)), eq(Product[Size], max_values(if(eq([Total], blank), blank, row_value(Product[Size])), table_values/all(Product[Size])))))",
            ),
        ]);
        opaque(&[
            "CALCULATE(SUM(Sales[Amount]), LASTNONBLANK(Product[Color], [Total]))",
            "CALCULATE(SUM(Sales[Amount]), LASTNONBLANK(Product[Size], 1))",
        ]);
    }

    #[test]
    fn a_column_is_filtered_by_the_values_of_another_one() {
        check(&[
            (
                "CALCULATE([Total], FILTER(ALL(Calendar), CONTAINS(VALUES(Calendar[Day]), Calendar[Day], Calendar[Day])))",
                "reset_filter@Calendar([Total], among_values(Calendar[Day], Calendar[Day]))",
            ),
            (
                "CALCULATE([Total], TREATAS(VALUES(Product[Size]), Sales[Units]), ALL(Product))",
                "replace_filter(remove_filter@Product/aside([Total]), among_values(Sales[Units], Product[Size]))",
            ),
            (
                "CALCULATE([Total], TREATAS(VALUES(Product[Color]), Sales[Kind]))",
                "replace_filter([Total], among_values/folded(Sales[Kind], Product[Color]))",
            ),
        ]);
        opaque(&[
            "CALCULATE([Total], TREATAS(VALUES(Product[Size]), Calendar[Day]))",
            "CALCULATE([Total], FILTER(ALL(Product), CONTAINS(VALUES(Product[Size]), Sales[Units], Product[Size])))",
            "SUMX(VALUES(Product[Size]), CALCULATE([Total], TREATAS(VALUES(Product[Size]), Sales[Units])))",
            "COUNTROWS(TREATAS(VALUES(Product[Size]), Sales[Units]))",
            "CONTAINS(VALUES(Product[Size]), Product[Size], Product[Size])",
        ]);
    }

    #[test]
    fn filters_on_a_table_are_recognized_through_a_column_of_the_formula() {
        check(&[
            (
                "ISCROSSFILTERED(Product)",
                "is_cross_filtered(Product[Color])",
            ),
            (
                "IF(ISCROSSFILTERED(Product), [Total], CALCULATE([Total], REMOVEFILTERS(Product), Product[Size] = 3))",
                "if(is_cross_filtered(Product[Size]), [Total], remove_filter@Product(replace_filter([Total], eq(Product[Size], 3))))",
            ),
            (
                "VAR latest = YEAR(CALCULATE(MAX(Calendar[Day]), REMOVEFILTERS())) RETURN CALCULATE([Total], REMOVEFILTERS(Product), Product[Size] = latest - 1)",
                r#"reset_filter@Product([Total], eq(coalesce(Product[Size], 0), coalesce(sub(if(eq(year(coalesce(remove_filter(max(Calendar[Day])), "1899-12-30")), blank), 0, year(coalesce(remove_filter(max(Calendar[Day])), "1899-12-30"))), 1), 0)))"#,
            ),
        ]);
    }

    #[test]
    fn a_period_is_compared_with_the_one_before_it() {
        check(&[(
            "CALCULATE([Total], REMOVEFILTERS(), Product[Size] = MAX(Sales[Units]))",
            "reset_filter([Total], eq(coalesce(Product[Size], 0), coalesce(max(Sales[Units]), 0)))",
        )]);
        for text in [
            "VAR top = MAX(Product[Size]) VAR units = MAXX(FILTER(Sales, Sales[Units] <= 9), Sales[Units]) VAR before = IF(units = 1, top - 1, top) VAR found = CALCULATE([Total], REMOVEFILTERS(), Product[Size] = before) VAR now = CALCULATE([Total], REMOVEFILTERS(Product), Product[Size] = top) + 0 VAR last = CALCULATE([Total], REMOVEFILTERS(Product), Product[Size] = before) + 0 RETURN IF(ISBLANK(found), BLANK(), DIVIDE(now - last, last))",
            "VAR shown = [Total] VAR places = SUMMARIZE(Product, Product[Color], Product[Size]) VAR result = SUMX(places, VAR color = Product[Color] VAR size = Product[Size] VAR now = CALCULATE([Total], REMOVEFILTERS(Product), Product[Color] = color, Product[Size] = size) VAR last = CALCULATE([Total], REMOVEFILTERS(Product), Product[Color] = color, Product[Size] = size - 1) RETURN IF(NOT ISBLANK(now) && NOT ISBLANK(last), now - last, BLANK())) RETURN IF(ISBLANK(shown), BLANK(), result)",
        ] {
            assert!(typed(text).is_object(), "{text}");
        }
    }

    #[test]
    fn popular_formulas_have_an_exact_shape() {
        check(&[
            (
                "CALCULATE([Total], DATESYTD(Calendar[Day], \"06-30\"))",
                "reset_filter@Calendar/calendar([Total], and(ge(Calendar[Day], date_add(date_trunc(date_add(max(Calendar[Day]), \"months\", 6), \"year\"), \"months\", -6)), le(Calendar[Day], max(Calendar[Day]))))",
            ),
            (
                "FORMAT(MAX(Calendar[Day]), \"hh:mm\")",
                "coalesce(concat(concat(if(lt(hour(max(Calendar[Day])), 10), concat(\"0\", to_string(hour(max(Calendar[Day])))), to_string(hour(max(Calendar[Day])))), \":\"), if(lt(minute(max(Calendar[Day])), 10), concat(\"0\", to_string(minute(max(Calendar[Day])))), to_string(minute(max(Calendar[Day]))))), \"\")",
            ),
            (
                "RANKX(ALL(Product), [Total])",
                "rank_values/desc_skip([Total], [Total], table_rows@Product/all())",
            ),
            (
                "CALCULATE([Total], FILTER(ALLSELECTED(Sales[Kind]), Sales[Kind] = \"a\"))",
                "selected_filter([Total], eq(Sales[Kind], \"a\"))",
            ),
            ("UPPER(\"a\")", "upper(to_string(\"a\"))"),
            (
                "LASTNONBLANK(Product[Size], [Total])",
                "max_values(if(eq([Total], blank), blank, row_value(Product[Size])), Product[Size])",
            ),
            (
                "CALCULATE([Total], Sales[Kind] = \"a\", Sales[Kind] = \"b\")",
                "replace_filter([Total], and(eq(Sales[Kind], \"a\"), eq(Sales[Kind], \"b\")))",
            ),
            (
                "\"Year: \" & IF(HASONEVALUE(Product[Size]), VALUES(Product[Size]), \"Many\")",
                "concat(\"Year: \", if(eq(if(is_blank(sum(1, eq(Product[Size], blank))), count_distinct(Product[Size]), add(count_distinct(Product[Size]), 1)), 1), coalesce(to_string(to_integer(selected_value(Product[Size], blank))), \"\"), \"Many\"))",
            ),
            (
                "AVERAGEX(Sales, RELATED(Product[Size]))",
                "avg(Product[Size], eq(Sales[Amount], Sales[Amount]))",
            ),
            (
                "CALCULATE([Total], USERELATIONSHIP(Sales[Units], Product[Size]))",
                "use_relationship([Total], Sales[Units], Product[Size])",
            ),
            (
                "CALCULATE([Total], ALLEXCEPT(Product, Product[Color]))",
                "remove_filter@Product/except([Total], Product[Color])",
            ),
            (
                "CALCULATE([Total], TREATAS({\"red\"}, Product[Color]))",
                "replace_filter([Total], eq(Product[Color], \"red\"))",
            ),
            (
                "CALCULATE([Total], TOPN(3, ALL(Product[Color]), [Total]))",
                "replace_filter([Total], among_values(Product[Color], top_values(table_values/all(Product[Color]), 3, descending([Total]))))",
            ),
            (
                "CALCULATE([Total], Calendar[Day] >= DATE(2024, 1, 1), Calendar[Day] < DATE(2024, 7, 1))",
                "replace_filter([Total], and(ge(Calendar[Day], \"2024-01-01\"), lt(coalesce(Calendar[Day], \"1899-12-30\"), \"2024-07-01\")))",
            ),
            (
                "COUNTROWS(FILTER(Product, [Total] > 5))",
                "sum_values(1, filter_values(table_rows@Product(), gt(coalesce([Total], 0), 5)))",
            ),
            (
                "PERCENTILE.INC(Sales[Amount], 0.9)",
                "percentile(Sales[Amount])",
            ),
            ("STDEV.P(Sales[Amount])", "stddev_pop(Sales[Amount])"),
            ("POWER([Total], 2)", "power([Total], 2)"),
            (
                "IFERROR(SUM(Sales[Amount]) / SUM(Sales[Units]), 0)",
                "if(and(ne(sum(Sales[Amount]), blank), eq(coalesce(sum(Sales[Units]), 0), 0)), 0, div(sum(Sales[Amount]), sum(Sales[Units])))",
            ),
            (
                "CONTAINSSTRING(SELECTEDVALUE(Sales[Kind]), \"bi\")",
                "gt(coalesce(position(to_string(selected_value(Sales[Kind], blank)), \"bi\"), 0), 0)",
            ),
            (
                "REPT(\"*\", SUM(Sales[Units]))",
                "if(lt(coalesce(sum(Sales[Units]), 0), 0), unavailable(blank), repeat(to_string(\"*\"), coalesce(sum(Sales[Units]), 0)))",
            ),
            (
                "WEEKNUM(MAX(Calendar[Day]), 2)",
                "add(to_integer(div(date_diff(date_trunc(date_trunc(max(Calendar[Day]), \"year\"), \"week_monday\"), date_trunc(max(Calendar[Day]), \"week_monday\")), 7)), 1)",
            ),
            (
                "MAX(Calendar[Day]) - MIN(Calendar[Day])",
                "if(eq(coalesce(max(Calendar[Day]), min(Calendar[Day])), blank), blank, date_span(coalesce(min(Calendar[Day]), \"1899-12-30\"), coalesce(max(Calendar[Day]), \"1899-12-30\")))",
            ),
            (
                "CEILING(SUM(Sales[Amount]), 0.5)",
                "mul(neg(if(lt(steady(neg(div(sum(Sales[Amount]), 0.5))), to_integer(steady(neg(div(sum(Sales[Amount]), 0.5))))), sub(to_integer(steady(neg(div(sum(Sales[Amount]), 0.5)))), 1), to_integer(steady(neg(div(sum(Sales[Amount]), 0.5)))))), 0.5)",
            ),
        ]);
        opaque(&[
            "IFERROR([Total] / 0, 0)",
            "CALCULATE([Total], FILTER(ALL(Product), [Total] > Product[Size]))",
            "CALCULATE([Total], CROSSFILTER(Sales[Units], Product[Size], BOTH))",
            "SEARCH(\"a?\", SELECTEDVALUE(Sales[Kind]), 1, 0)",
            "CEILING(SUM(Sales[Amount]), -1)",
            "CALCULATE([Total], DATESYTD(Calendar[Day], \"02-28\"))",
            "PERCENTILE.INC(Sales[Amount], 1.5)",
        ]);
    }

    #[test]
    fn calculated_columns_are_derived_in_the_order_they_need() {
        let column = |name: &str, text: &str| json!({"entity":"Sales","name":name,"text":text});
        let request = json!({"protocol":PROTOCOL,
            "expressions":[{"entity":"Sales","name":"Result","text":"CALCULATE([Total], Sales[Half] = 2)"}],
            "measures":["Total","Result"],
            "fields":[["Sales","Day","date"],["Sales","Kind","string"],["Product","Color","string"]],
            "columns":[column("Label", "\"H\" & [Half]"), column("Half", "INT(([Month] + 5) / 6)"),
                column("Month", "MONTH([Day])"), column("Color", "RELATED(Product[Color])"),
                column("Whole", "SUM(Sales[Half])"), column("Loop", "[Loop] + 1"), column("Kind", "1")]});
        let answer = compile(&request).unwrap();
        assert!(answer["results"][0].is_object());
        let found = answer["columns"].as_array().unwrap();
        assert_eq!(found[0][1], "string");
        assert_eq!(found[1][1], "integer");
        assert_eq!(
            shown(&found[2][0]),
            "month(coalesce(Sales[Day], \"1899-12-30\"))"
        );
        assert!(found[3..].iter().all(Value::is_null), "{found:?}");
    }

    #[test]
    fn rows_of_a_table_and_computed_dates_have_exact_shapes() {
        check(&[
            (
                "VAR rate = [Total] RETURN SUMX(Sales, Sales[Units] * rate)",
                "sum_values(mul(row_value(Sales[Units]), outer_context([Total])), table_values@Sales/every(Sales[Units]))",
            ),
            (
                "SUMX(TOPN(2, Sales, Sales[Units], DESC), Sales[Units])",
                "sum_values(row_value(Sales[Units]), top_values(table_values@Sales/every(Sales[Units]), 2, descending(row_value(Sales[Units]))))",
            ),
            (
                "SUMX(CALCULATETABLE(Sales, Product[Size] = 3), Sales[Units])",
                "replace_filter(sum(Sales[Units], true), eq(Product[Size], 3))",
            ),
            (
                "IF(SELECTEDVALUE(Product[Color]) = \"x\", MIN([Total], [Result]))",
                "if(eq(selected_value(Product[Color], blank), \"x\"), if(eq(coalesce([Total], [Result]), blank), blank, if(lt(coalesce([Total], 0), coalesce([Result], 0)), coalesce([Total], 0), coalesce([Result], 0))), blank)",
            ),
            (
                "VAR d = MAX(Calendar[Day]) RETURN CALCULATE([Total], REMOVEFILTERS(Calendar), TREATAS({d}, Calendar[Day]))",
                "reset_filter@Calendar([Total], eq(Calendar[Day], max(Calendar[Day])))",
            ),
            (
                "VAR d = MAX(Calendar[Day]) RETURN CALCULATE([Total], ALLEXCEPT(Calendar, Calendar[Month]), Calendar[Day] <= d)",
                "reset_filter@Calendar/except([Total], le(coalesce(Calendar[Day], \"1899-12-30\"), coalesce(max(Calendar[Day]), \"1899-12-30\")), Calendar[Month])",
            ),
            (
                "VAR d = MAX(Calendar[Day]) RETURN CALCULATE([Total], DATESBETWEEN(Calendar[Day], DATE(2023, 1, 1), d), Product[Size] <= MAX(Product[Size]))",
                "reset_filter@Calendar/calendar([Total], and(and(ge(Calendar[Day], \"2023-01-01\"), or(eq(max(Calendar[Day]), blank), le(Calendar[Day], max(Calendar[Day])))), le(coalesce(Product[Size], 0), coalesce(max(Product[Size]), 0))), Product[Size])",
            ),
            (
                "DATE(2026, 1, 15) + TIME(6, 0, 0)",
                "\"2026-01-15T06:00:00\"",
            ),
        ]);
        opaque(&[
            "CALCULATE([Total], TREATAS({[Total]}, Sales[Units]))",
            "CALCULATE([Total], DATESBETWEEN(Calendar[Day], DATE(2023, 1, 1), MAX(Calendar[Day])), Calendar[Month] = MAX(Calendar[Month]))",
        ]);
    }
}
