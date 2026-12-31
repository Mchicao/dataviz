use super::context::{
    AMONG, OUTER, RELATED, ScalarType, aggregate, and_filter, calculated, children,
    distinct_values, equal, is_field, is_literal, is_predicate, listing, measure, modified, named,
    node_from_value, nullable, numeric, one, outer_free_fields, scalar_type, shaped,
    supported_scope, true_node, unwrap_outer,
};
use super::functions::{unavailable, when};
use super::*;

const ASIDE: &str = "aside";
pub(super) const LINKED: &str = "linked";
pub(super) const CHAINED: &str = "chained";
pub(super) const NONBLANK: &str = "nonblank";
pub(super) const CROSSED: &str = "crossed";
pub(super) const FRAMED: &str = "framed";
pub(super) const RANKED: &str = "ranked";
const SPARED: &str = "spared";
const ORDER: [&str; 9] = [
    "kept",
    "replacing",
    "selected_rows",
    "reset_rows",
    "cleared",
    "restored",
    SPARED,
    "ALL",
    "ALLSELECTED",
];

fn entity_of(value: &Value) -> Lowered<&str> {
    value["name"]
        .as_str()
        .filter(|name| !name.is_empty())
        .ok_or(Fail::Unsupported)
}

pub(super) fn columns(filter: &Value) -> Vec<Value> {
    if matches!(kind(filter), "cleared" | "restored") {
        return children(filter).to_vec();
    }
    if kind(filter) == SPARED {
        return Vec::new();
    }
    let Some(test) = children(filter).first().map(unwrap_outer) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    outer_free_fields(&test, &mut found);
    found.into_iter().cloned().collect()
}

fn owned(filter: &Value, entity: &Value) -> bool {
    columns(filter)
        .iter()
        .any(|field| field["entity"] == *entity)
}

fn is_scalar(value: &Value) -> bool {
    match kind(value) {
        "unary" | "binary" | "conditional" | "func" => true,
        "modify" => matches!(
            value["name"].as_str(),
            Some(
                "multiple_round"
                    | "fixed_text"
                    | "total"
                    | "largest"
                    | "smallest"
                    | "mean"
                    | "rank_listed"
                    | "unavailable"
            )
        ),
        _ => false,
    }
}

fn context_bound(value: &Value) -> bool {
    match kind(value) {
        "agg" | "measure_ref" => true,
        "captured" => false,
        "modify" if value["name"] == "row_value" => false,
        "modify" if value["name"] != OUTER && !is_scalar(value) => true,
        _ => children(value).iter().any(context_bound),
    }
}

fn depends(filter: &Value) -> bool {
    match kind(filter) {
        "prior_rows" => true,
        "cleared" | "restored" | SPARED => false,
        _ => children(filter).first().is_some_and(context_bound),
    }
}

pub(super) fn reads_related(predicate: &Value) -> bool {
    let shown = unwrap_outer(predicate);
    let mut fields = Vec::new();
    outer_free_fields(&shown, &mut fields);
    fields.iter().any(|field| field["op"] == RELATED)
}

fn row_entity(predicate: &Node, table: Option<&str>) -> Lowered<String> {
    let shown = unwrap_outer(&predicate.value);
    let mut fields = Vec::new();
    outer_free_fields(&shown, &mut fields);
    let own = fields.iter().find(|field| field["op"] != RELATED);
    let entity = match own {
        Some(field) => field["entity"].as_str(),
        None => table.filter(|_| !fields.is_empty()),
    };
    let entity = entity.ok_or(Fail::Unsupported)?;
    if !is_predicate(predicate) || !supported_scope(&predicate.value, Some(entity)) {
        return Err(Fail::Unsupported);
    }
    Ok(entity.to_owned())
}

pub(super) fn child(value: &Value, index: usize) -> Lowered<Node> {
    node_from_value(children(value).get(index).ok_or(Fail::Unsupported)?.clone())
}

pub(super) fn kept(filter: Node) -> Lowered<Node> {
    if matches!(
        kind(&filter.value),
        "table" | "filtered_table" | "filtered_values" | "values"
    ) {
        return Ok(filter);
    }
    let predicate = if kind(&filter.value) == "replacing" {
        child(&filter.value, 0)?
    } else {
        filter
    };
    let entity = row_entity(&predicate, None)?;
    named("kept", &entity, vec![predicate])
}

pub(super) fn filtered(table: &Node, predicate: Node) -> Lowered<Node> {
    let source = kind(&table.value);
    if source == "restored" {
        let given = children(&table.value);
        let used = columns(&named("replacing", "", vec![predicate.clone()])?.value);
        row_entity(&predicate, None)?;
        if given.len() != used.len() || !given.iter().all(|field| used.contains(field)) {
            return Err(Fail::Unsupported);
        }
        return named("selected_rows", "", vec![predicate]);
    }
    if matches!(source, "cleared" | "values") {
        let entity = row_entity(&predicate, None)?;
        let replacing = named("replacing", "", vec![predicate.clone()])?;
        let given = children(&table.value);
        let used = columns(&replacing.value);
        if given.len() != used.len() || !given.iter().all(|field| used.contains(field)) {
            return Err(Fail::Unsupported);
        }
        if source == "cleared" {
            return Ok(replacing);
        }
        let field = child(&table.value, 0)?;
        let mut rows = named("filtered_values", &entity, vec![predicate, field])?;
        rows.value["distinct"] = table.value["distinct"].clone();
        return Ok(rows);
    }
    let entity = entity_of(&table.value)?;
    if source == "ALL"
        && let Some([partition, order]) = earlier_in_partition(entity, &predicate.value)
    {
        let fields = vec![node_from_value(partition)?, node_from_value(order)?];
        return named("prior_rows", entity, fields);
    }
    let joined = source.starts_with("ALL") && reads_related(&predicate.value);
    if joined || row_entity(&predicate, Some(entity))? != entity {
        return Err(Fail::Unsupported);
    }
    let (rows, predicate) = match source {
        "ALL" => ("reset_rows", predicate),
        "ALLSELECTED" => ("selected_rows", predicate),
        "table" => ("filtered_table", predicate),
        "filtered_table" => (
            "filtered_table",
            and_filter(child(&table.value, 0)?, predicate)?,
        ),
        _ => return Err(Fail::Unsupported),
    };
    named(rows, entity, vec![predicate])
}

fn bare(value: &Value) -> Value {
    if kind(value) == "func" && value["name"] == "coalesce" {
        return unwrap_outer(&children(value)[0]);
    }
    unwrap_outer(value)
}

fn earlier_in_partition(entity: &str, predicate: &Value) -> Option<[Value; 2]> {
    let [missing, both] = children(predicate) else {
        return None;
    };
    let [same, earlier] = children(both) else {
        return None;
    };
    let [partition, selected] = children(same) else {
        return None;
    };
    let [order, minimum] = children(earlier) else {
        return None;
    };
    let tested = unwrap_outer(blank_tested(missing)?);
    let [partition, selected, order, minimum] = [partition, selected, order, minimum].map(bare);
    let owned = [&partition, &order]
        .iter()
        .all(|value| kind(value) == "field_ref" && value["entity"] == entity);
    let matched = owned
        && predicate["op"] == "or"
        && both["op"] == "and"
        && same["op"] == "eq"
        && earlier["op"] == "lt"
        && tested == selected
        && selected["name"] == "selected_value"
        && selected["children"][0] == partition
        && is_blank(&selected["children"][1])
        && minimum["name"] == "min"
        && children(&minimum) == std::slice::from_ref(&order);
    matched.then_some([partition, order])
}

fn clash(inner: &Value, outer: &Value) -> bool {
    let (first, second) = (kind(inner), kind(outer));
    let given = columns(outer);
    let shared = columns(inner).iter().any(|field| given.contains(field));
    let ordered = matches!(
        (first, second),
        ("kept", "kept") | ("kept" | "replacing", "cleared")
    );
    if shared && !ordered {
        return true;
    }
    let everything = inner["name"] == "";
    if depends(outer) {
        return match (first, second) {
            ("replacing" | "cleared", "reset_rows" | "replacing" | "kept")
            | ("kept" | "restored", "replacing" | "kept") => false,
            ("kept", "reset_rows") => outer["op"] == "" || owned(inner, &outer["name"]),
            ("ALL" | "ALLSELECTED", "reset_rows") => {
                everything || outer["name"] == "" || inner["name"] == outer["name"]
            }
            ("ALL" | "ALLSELECTED", "replacing" | "kept") => {
                everything || owned(outer, &inner["name"])
            }
            _ => true,
        };
    }
    matches!(
        (first, second),
        ("selected_rows", _)
            | (_, "selected_rows")
            | ("reset_rows", "reset_rows" | "restored")
            | ("kept", "reset_rows")
            | (
                "cleared" | "restored" | "ALL" | "ALLSELECTED",
                "ALLSELECTED"
            )
            | ("restored", "ALL" | SPARED)
            | (SPARED, "restored" | "ALLSELECTED")
    )
}

fn within_dates(first: &Value, second: &Value) -> Lowered<Option<Node>> {
    let calendar = |filter: &Value| kind(filter) == "reset_rows" && filter["op"] == "calendar";
    let (dates, other) = match (calendar(first), calendar(second)) {
        (true, false) => (first, second),
        (false, true) => (second, first),
        _ => return Ok(None),
    };
    if kind(other) != "replacing" || owned(other, &dates["name"]) {
        return Ok(None);
    }
    let mut parts = children(dates).iter().cloned();
    let range = node_from_value(parts.next().ok_or(Fail::Unsupported)?)?;
    let mut args = vec![binary("and", range, child(other, 0)?)?];
    let mut cleared: Vec<Value> = parts.collect();
    for field in columns(other) {
        if !cleared.contains(&field) {
            cleared.push(field);
        }
    }
    args.extend(
        cleared
            .into_iter()
            .map(node_from_value)
            .collect::<Lowered<Vec<_>>>()?,
    );
    let mut joined = named("reset_rows", entity_of(dates)?, args)?;
    joined.value["op"] = json!("calendar");
    Ok(Some(joined))
}

fn combined(dependent: Vec<Node>) -> Lowered<Option<Node>> {
    let mut dependent = dependent.into_iter();
    let Some(mut outer) = dependent.next() else {
        return Ok(None);
    };
    for filter in dependent {
        if let Some(joined) = within_dates(&outer.value, &filter.value)? {
            outer = joined;
            continue;
        }
        if kind(&outer.value) != "replacing" || kind(&filter.value) != "replacing" {
            return Err(Fail::Unsupported);
        }
        let both = binary("and", child(&outer.value, 0)?, child(&filter.value, 0)?)?;
        outer = named("replacing", "", vec![both])?;
    }
    Ok(Some(outer))
}

fn settled(layers: &mut Vec<Node>, mut outer: Node) -> Lowered<Node> {
    let everything = |layer: &Node| kind(&layer.value) == "ALL" && layer.value["name"] == "";
    if kind(&outer.value) == "replacing" && layers.iter().any(everything) {
        layers.retain(|layer| !matches!(kind(&layer.value), "ALL" | "cleared"));
        return named("reset_rows", "", vec![child(&outer.value, 0)?]);
    }
    let used = columns(&outer.value);
    let whole = |layer: &Value| {
        kind(layer) == "ALL" && used.iter().all(|field| field["entity"] == layer["name"])
    };
    if kind(&outer.value) == "replacing"
        && let Some(layer) = layers.iter().find(|layer| whole(&layer.value))
    {
        let test = child(&outer.value, 0)?;
        outer = named("reset_rows", entity_of(&layer.value)?, vec![test])?;
    }
    let spared = |layer: &Value| {
        kind(layer) == SPARED && used.iter().all(|field| field["entity"] == layer["name"])
    };
    if kind(&outer.value) == "replacing"
        && let Some(place) = layers.iter().position(|layer| spared(&layer.value))
    {
        let layer = layers.remove(place);
        let mut parts = vec![child(&outer.value, 0)?];
        for field in children(&layer.value) {
            parts.push(node_from_value(field.clone())?);
        }
        outer = named("reset_rows", entity_of(&layer.value)?, parts)?;
        outer.value["op"] = json!("except");
    }
    if kind(&outer.value) == "replacing" {
        layers.retain(|layer| {
            kind(&layer.value) != "cleared"
                || !children(&layer.value)
                    .iter()
                    .all(|field| used.contains(field))
        });
    }
    if kind(&outer.value) == "reset_rows" {
        let entity = &outer.value["name"];
        layers.retain(|layer| {
            let cleared = kind(&layer.value) == "cleared"
                && children(&layer.value)
                    .iter()
                    .all(|field| field["entity"] == *entity);
            !cleared && !whole(&layer.value)
        });
    }
    for layer in layers {
        if matches!(kind(&layer.value), "ALL" | "ALLSELECTED") {
            layer.value["op"] = json!(ASIDE);
        }
    }
    Ok(outer)
}

fn single_date(value: &Value) -> Lowered<Node> {
    let value = unwrap_outer(value);
    let mut found = &value;
    while kind(found) == "modify" {
        found = children(found).first().ok_or(Fail::Unsupported)?;
    }
    if kind(found) != "agg" {
        return Err(Fail::Unsupported);
    }
    let field = child(found, 0)?;
    let entity = field.value["entity"].as_str().ok_or(Fail::Unsupported)?;
    if !is_field(&field) {
        return Err(Fail::Unsupported);
    }
    let test = binary("eq", field.clone(), node_from_value(value.clone())?)?;
    node(
        "reset_rows",
        Value::Null,
        "unknown",
        entity,
        "",
        "calendar",
        vec![test],
    )
}

fn dated_entity(filter: &Value) -> Option<Value> {
    if kind(filter) != "replacing" {
        return None;
    }
    let mut given = columns(filter).into_iter();
    let dated = given.find(|field| scalar_type(field) == Some(ScalarType::Date))?;
    Some(dated["entity"].clone())
}

pub(super) fn pure(value: &Value) -> bool {
    match kind(value) {
        "literal" | "measure_ref" => true,
        "unary" | "binary" | "conditional" | "func" => children(value).iter().all(pure),
        _ => false,
    }
}

pub(super) fn entity_rows(table: &Value) -> Lowered<Option<Node>> {
    let shape = match kind(table) {
        "table" => "",
        "ALL" => "all",
        "ALLSELECTED" => "selected",
        _ => return Ok(None),
    };
    let entity = table["name"].as_str().filter(|name| !name.is_empty());
    let rows = entity.map(|entity| shaped("table_rows", entity, shape, Vec::new()));
    rows.transpose()
}

fn row_table(rows: &Value) -> Option<&Value> {
    if kind(rows) == "modify" && rows["name"] == "table_rows" {
        return rows["entity"].as_str().map(|_| &rows["entity"]);
    }
    children(rows).first().and_then(row_table)
}

fn by_entity(filter: &Value) -> bool {
    kind(filter) == "kept" && children(filter)[0]["name"] == AMONG
}

fn met(filters: Vec<Node>) -> Lowered<Vec<Node>> {
    let mut found: Vec<Node> = Vec::with_capacity(filters.len());
    for filter in filters {
        let steady = kind(&filter.value) == "replacing" && !depends(&filter.value);
        let given = columns(&filter.value);
        let same = |known: &&mut Node| {
            let known = &known.value;
            let shared = columns(known);
            let equal = shared.len() == given.len() && shared.iter().all(|f| given.contains(f));
            kind(known) == "replacing" && !depends(known) && equal
        };
        let known = found.iter_mut().filter(|_| steady).find(same);
        if let Some(known) = known {
            let both = binary("and", child(&known.value, 0)?, child(&filter.value, 0)?)?;
            *known = named("replacing", "", vec![both])?;
        } else {
            found.push(filter);
        }
    }
    Ok(found)
}

fn layered(filters: Vec<Node>) -> Lowered<Vec<Node>> {
    let rows = |filter: &Node| {
        matches!(
            kind(&filter.value),
            "filtered_table" | "filtered_values" | "prior_rows"
        )
    };
    let mut given = Vec::with_capacity(filters.len());
    for filter in filters {
        if planned(&filter.value) {
            let [column]: [Value; 1] = row_columns(&filter.value)
                .try_into()
                .map_err(|_| Fail::Unsupported)?;
            let test = among(node_from_value(column)?, &filter.value)?;
            given.push(named("replacing", "", vec![test])?);
            continue;
        }
        if kind(&filter.value) == NONBLANK {
            given.push(nonblank_rows(&filter.value)?);
            continue;
        }
        if kind(&filter.value) == "values" {
            let test = among(child(&filter.value, 0)?, &filter.value)?;
            given.push(named("replacing", "", vec![test])?);
            continue;
        }
        given.push(if rows(&filter) || ORDER.contains(&kind(&filter.value)) {
            filter
        } else if scalar_type(&filter.value) == Some(ScalarType::Date) {
            single_date(&filter.value)?
        } else {
            row_entity(&filter, None)?;
            named("replacing", "", vec![filter])?
        });
    }
    let given = met(given)?;
    let several = given.len() > 1;
    if several && given.iter().any(|filter| by_entity(&filter.value)) {
        return Err(Fail::Unsupported);
    }
    if !several {
        return Ok(given);
    }
    if given.iter().any(rows) {
        let narrowing = given.iter().all(|filter| {
            (rows(filter) || kind(&filter.value) == "kept") && !depends(&filter.value)
        });
        return narrowing.then_some(given).ok_or(Fail::Unsupported);
    }
    let (dependent, mut layers): (Vec<_>, Vec<_>) =
        given.into_iter().partition(|filter| depends(&filter.value));
    let outer = match combined(dependent)? {
        Some(outer) => Some(settled(&mut layers, outer)?),
        None => None,
    };
    layers.sort_by_key(|layer| {
        let place = ORDER.iter().position(|name| *name == kind(&layer.value));
        (place, dated_entity(&layer.value).is_some())
    });
    layers.extend(outer);
    for (index, inner) in layers.iter().enumerate() {
        let Some(entity) = dated_entity(&inner.value) else {
            continue;
        };
        let cleared = |outer: &&Node| !matches!(kind(&outer.value), "ALL" | "cleared");
        let lost = |outer: &Node| {
            let name = &outer.value["name"];
            let whole = kind(&outer.value) != "replacing" && (*name == entity || name == "");
            whole || owned(&outer.value, &entity)
        };
        if layers[index + 1..].iter().filter(cleared).any(lost) {
            return Err(Fail::Unsupported);
        }
    }
    for (index, outer) in layers.iter().enumerate() {
        if layers[..index]
            .iter()
            .any(|inner| clash(&inner.value, &outer.value))
        {
            return Err(Fail::Unsupported);
        }
    }
    Ok(layers)
}

fn applied(body: Node, filter: &Value) -> Lowered<Node> {
    let entity = filter["name"].as_str().ok_or(Fail::Unsupported)?;
    let shape = filter["op"].as_str().ok_or(Fail::Unsupported)?;
    let modifier = match kind(filter) {
        "kept" | "filtered_table" | "filtered_values" => return filter_aggregate(body, filter),
        "reset_rows" => "reset_filter",
        "selected_rows" => "selected_filter",
        "replacing" => "replace_filter",
        "cleared" | "ALL" => "remove_filter",
        "restored" => "restore_filter",
        "ALLSELECTED" => "all_selected",
        SPARED => {
            let mut args = vec![body];
            args.extend(
                children(filter)
                    .iter()
                    .map(|field| node_from_value(field.clone()))
                    .collect::<Lowered<Vec<_>>>()?,
            );
            return shaped("remove_filter", entity, "except", args);
        }
        "prior_rows"
            if kind(&body.value) == "agg"
                && body.value["entity"] == entity
                && children(&body.value).len() == 1 =>
        {
            "prior_in_partition"
        }
        _ => return Err(Fail::Unsupported),
    };
    let mut args = vec![body];
    for child in children(filter) {
        args.push(node_from_value(unwrap_outer(child))?);
    }
    shaped(modifier, entity, shape, args)
}

fn filter_aggregate(body: Node, filter: &Value) -> Lowered<Node> {
    let entity = entity_of(filter)?;
    let predicate = children(filter).first().ok_or(Fail::Unsupported)?;
    let test = node_from_value(unwrap_outer(predicate))?;
    if kind(&body.value) != "agg" || body.value["entity"] != entity || calculated(predicate) {
        return modified("add_filter", entity, vec![body, test]);
    }
    let name = body.value["name"].as_str().ok_or(Fail::Unsupported)?;
    let operand = child(&body.value, 0)?;
    let test = if children(&body.value).len() > 1 {
        and_filter(test, child(&body.value, 1)?)?
    } else {
        test
    };
    aggregate(name, entity, vec![operand, test])
}

fn planned(table: &Value) -> bool {
    kind(table) == "modify"
        && matches!(
            table["name"].as_str(),
            Some("filter_values" | "top_values" | "table_rows")
        )
}

pub(super) fn is_rows(table: &Value) -> bool {
    planned(table)
        || matches!(
            kind(table),
            "values"
                | "cleared"
                | "restored"
                | "filtered_values"
                | "replacing"
                | "summarized"
                | "extended"
        )
}

pub(super) fn carried(table: &Value, rows: Node) -> Lowered<Node> {
    let Some(names) = table["value"].as_array() else {
        return Ok(rows);
    };
    let mut parts = vec![rows];
    for index in 0..names.len() {
        parts.push(child(table, index + 1)?);
    }
    listing("extended", names.clone(), parts)
}

pub(super) fn row_columns(table: &Value) -> Vec<Value> {
    let inner = children(table);
    match kind(table) {
        "field_ref" => vec![table.clone()],
        "filtered_values" => inner[1..].to_vec(),
        "replacing" => columns(table),
        "captured" | "extended" => row_columns(&inner[0]),
        "modify" if table["name"] == "table_rows" => Vec::new(),
        "modify" if table["name"] != "table_values" => row_columns(&inner[0]),
        _ => inner.to_vec(),
    }
}

fn rebuilt(value: &Value, map: &mut dyn FnMut(&Value) -> Lowered<Value>) -> Lowered<Value> {
    let mut result = value.clone();
    result["children"] = children(value)
        .iter()
        .map(map)
        .collect::<Lowered<Vec<_>>>()?
        .into();
    Ok(result)
}

fn placed(name: &str, value: &Value) -> Lowered<Value> {
    Ok(modified(name, "", vec![node_from_value(value.clone())?])?.value)
}

pub(super) fn with_row_values(value: Node, columns: &[&Value]) -> Lowered<Node> {
    fn mapped(value: &Value, columns: &[&Value]) -> Lowered<Value> {
        match kind(value) {
            "field_ref" if columns.contains(&value) => placed("row_value", value),
            _ if is_scalar(value) => rebuilt(value, &mut |inner| mapped(inner, columns)),
            _ => Ok(value.clone()),
        }
    }
    let found = mapped(&value.value, columns)?;
    if found == value.value {
        return Ok(value);
    }
    Ok(nullable(node_from_value(found)?))
}

pub(super) fn closed(value: Node) -> Lowered<Node> {
    fn mapped(value: &Value) -> Lowered<Value> {
        if kind(value) != "captured" {
            return rebuilt(value, &mut mapped);
        }
        let levels = value["value"].as_u64().ok_or(Fail::Unsupported)?;
        let inner = captured(
            node_from_value(children(value)[0].clone())?,
            levels.saturating_sub(1) as usize,
        )?;
        placed("outer_context", &inner.value)
    }
    if !captures(&value.value) {
        return Ok(value);
    }
    Ok(nullable(node_from_value(mapped(&value.value)?)?))
}

pub(super) fn rebased(value: Node, active: usize) -> Lowered<Node> {
    fn mapped(value: &Value, active: u64) -> Lowered<Value> {
        match kind(value) {
            "captured" => {
                let levels = value["value"]
                    .as_u64()
                    .and_then(|levels| levels.checked_sub(active))
                    .ok_or(Fail::Unsupported)?;
                let inner = node_from_value(children(value)[0].clone())?;
                Ok(captured(inner, levels as usize)?.value)
            }
            "modify" if value["name"] == "row_value" => Ok(value.clone()),
            "modify" if value["name"] != OUTER && !is_scalar(value) => Err(Fail::Unsupported),
            "agg" | "measure_ref" => Err(Fail::Unsupported),
            _ => rebuilt(value, &mut |inner| mapped(inner, active)),
        }
    }
    let class = value.class;
    let mut result = node_from_value(mapped(&value.value, active as u64)?)?;
    result.class = class;
    Ok(result)
}

pub(super) fn among(column: Node, table: &Value) -> Lowered<Node> {
    let [given]: [Value; 1] = row_columns(table)
        .try_into()
        .map_err(|_| Fail::Unsupported)?;
    let exact = given == column.value
        || matches!(
            scalar_type(&given),
            Some(ScalarType::Integer | ScalarType::Date)
        );
    let folded = !exact && scalar_type(&given) == Some(ScalarType::Text);
    if !(exact || folded) || !is_field(&column) || scalar_type(&column.value) != scalar_type(&given)
    {
        return Err(Fail::Unsupported);
    }
    let shape = if folded { "folded" } else { "" };
    shaped(AMONG, "", shape, vec![column, rows_of(table, 0)?])
}

pub(super) fn row_predicate(value: &Value, rows: bool) -> Lowered<Value> {
    match kind(value) {
        "modify" if value["name"] == AMONG => Err(Fail::Unsupported),
        "field_ref" if rows => placed("row_value", value),
        "modify" if value["name"] == OUTER => placed("outer_context", &children(value)[0]),
        "modify" if !is_scalar(value) => placed("outer_context", value),
        "agg" => placed("outer_context", value),
        _ => rebuilt(value, &mut |inner| row_predicate(inner, rows)),
    }
}

pub(super) fn grouped(
    table: &Value,
    columns: &[Node],
    names: Vec<Value>,
    bodies: Vec<Node>,
) -> Lowered<Node> {
    let entity = entity_of(table)?;
    let known = |field: &Value| {
        field["entity"] == entity
            && scalar_type(field).is_some_and(|kind| kind != ScalarType::Unknown)
    };
    let fields: Vec<_> = columns.iter().map(|column| column.value.clone()).collect();
    if names.is_empty()
        || !fields.iter().all(|field| field["entity"] == entity)
        || !self::columns(table).iter().all(known)
        || !bodies.iter().all(|body| kind(&body.value) == "measure_ref")
    {
        return Err(Fail::Unsupported);
    }
    let first = columns.first().ok_or(Fail::Unsupported)?.clone();
    let mut test = node_from_value(row_predicate(&children(table)[0], false)?)?;
    for column in columns {
        let current = modified("row_value", "", vec![column.clone()])?;
        test = binary("and", test, binary("eq", column.clone(), current)?)?;
    }
    let every = named("cleared", "", columns.to_vec())?;
    let count = modified(
        "reset_filter",
        "",
        vec![distinct_values(first)?, test.clone()],
    )?;
    let present = binary("gt", count, literal(json!(0), "integer")?)?;
    let rows = vec![rows_of(&every.value, 0)?, present];
    let mut parts = vec![modified("filter_values", "", rows)?];
    for body in bodies {
        parts.push(modified("reset_filter", entity, vec![body, test.clone()])?);
    }
    listing("extended", names, parts)
}

pub(super) fn counted_through(body: &Node, table: &Value) -> Lowered<Node> {
    let entity = entity_of(table)?;
    let counted = children(&body.value).get(1).ok_or(Fail::Unsupported)?;
    let field = child(counted, 0)?;
    if !is_field(&field) || distinct_values(field.clone())?.value != body.value {
        return Err(Fail::Unsupported);
    }
    if field.value["entity"] == entity {
        return Ok(body.clone());
    }
    let present = aggregate("sum", entity, vec![one()?, true_node()?])?;
    let mut rows = modified("table_values", entity, vec![field])?;
    rows.value["distinct"] = json!(true);
    let count = modified("sum_values", "", vec![one()?, rows])?;
    let missing = binary("eq", present, blank()?)?;
    Ok(nullable(when(missing, blank()?, count)?))
}

fn searched_rows(given: &Value) -> Lowered<Node> {
    let column = child(given, 0)?;
    match kind(&column.value) {
        "field_ref" => named("values", "", vec![column]),
        "cleared" | "restored" => Ok(column),
        _ => Err(Fail::Unsupported),
    }
}

pub(super) fn nonblank_value(given: &Value) -> Lowered<Node> {
    let (column, body) = (child(given, 0)?, child(given, 1)?);
    let shape = given["op"].as_str().ok_or(Fail::Unsupported)?;
    let rows = searched_rows(given)?;
    if is_literal(&body) && !is_blank(&body.value) && is_field(&column) {
        let entity = column.value["entity"].as_str().ok_or(Fail::Unsupported)?;
        return aggregate(shape, entity, vec![column.clone()]);
    }
    let [field]: [Value; 1] = row_columns(&rows.value)
        .try_into()
        .map_err(|_| Fail::Unsupported)?;
    let known = scalar_type(&field).is_some_and(|kind| kind != ScalarType::Unknown);
    if !known || kind(&body.value) != "measure_ref" {
        return Err(Fail::Unsupported);
    }
    let shown = modified("row_value", "", vec![node_from_value(field)?])?;
    let shown = when(binary("eq", body, blank()?)?, blank()?, shown)?;
    let name = format!("{shape}_values");
    modified(&name, "", vec![shown, rows_of(&rows.value, 0)?])
}

fn nonblank_rows(given: &Value) -> Lowered<Node> {
    let body = child(given, 1)?;
    let shape = given["op"].as_str().ok_or(Fail::Unsupported)?;
    let rows = searched_rows(given)?;
    let [field]: [Value; 1] = row_columns(&rows.value)
        .try_into()
        .map_err(|_| Fail::Unsupported)?;
    let ordered = matches!(
        scalar_type(&field),
        Some(ScalarType::Integer | ScalarType::Number | ScalarType::Date)
    );
    if !ordered || kind(&body.value) != "measure_ref" {
        return Err(Fail::Unsupported);
    }
    let field = node_from_value(field)?;
    let rows = rows_of(&rows.value, 0)?;
    let missing = binary("eq", body.clone(), blank()?)?;
    let over = |name: &str, shown: Node| {
        let shown = when(missing.clone(), blank()?, shown)?;
        let value = modified(name, "", vec![shown, rows.clone()])?;
        named("modify", OUTER, vec![value])
    };
    let last = over(
        &format!("{shape}_values"),
        modified("row_value", "", vec![field.clone()])?,
    )?;
    let found = over("sum_values", one()?)?;
    let nothing = when(
        binary("eq", found, blank()?)?,
        literal(json!(false), "boolean")?,
        unavailable()?,
    )?;
    let test = when(
        binary("eq", last.clone(), blank()?)?,
        nothing,
        binary("eq", field, last)?,
    )?;
    named("replacing", "", vec![test])
}

pub(super) fn rows_of(table: &Value, active: usize) -> Lowered<Node> {
    let distinct = table["distinct"] == true;
    let base = |entity: &str, shape: &str, distinct: bool, fields: &[Value]| {
        let fields = fields
            .iter()
            .map(|field| node_from_value(field.clone()))
            .collect::<Lowered<Vec<_>>>()?;
        let mut rows = shaped("table_values", entity, shape, fields)?;
        rows.value["distinct"] = json!(distinct);
        captured(rows, active)
    };
    let given = row_columns(table);
    match kind(table) {
        "values" | "filtered_values" if active == 0 && !distinct => {
            let rows = node_from_value(given.first().ok_or(Fail::Unsupported)?.clone())?;
            narrowed(table, rows)
        }
        "values" | "filtered_values" => narrowed(table, base("", "", distinct, &given)?),
        "cleared" => base("", "all", distinct, &given),
        "restored" => base("", "selected", false, &given),
        "summarized" => {
            let shape = table["op"].as_str().ok_or(Fail::Unsupported)?;
            base(entity_of(table)?, shape, true, &given)
        }
        "extended" => rows_of(&children(table)[0], active),
        "replacing" => narrowed(table, base("", "all", false, &given)?),
        _ if planned(table) => node_from_value(table.clone()),
        _ => Err(Fail::Unsupported),
    }
}

fn narrowed(table: &Value, rows: Node) -> Lowered<Node> {
    if kind(table) == "values" {
        return Ok(rows);
    }
    let test = node_from_value(row_predicate(&children(table)[0], true)?)?;
    modified("filter_values", "", vec![rows, test])
}

pub(super) fn captures(value: &Value) -> bool {
    kind(value) == "captured" || children(value).iter().any(captures)
}

pub(super) fn captured(value: Node, levels: usize) -> Lowered<Node> {
    if levels == 0 {
        return Ok(value);
    }
    node(
        "captured",
        json!(levels),
        "unknown",
        "",
        "",
        "",
        vec![value],
    )
}

pub(super) fn enclosed(body: Node, wrap: &dyn Fn(Node) -> Lowered<Node>) -> Lowered<Node> {
    if !captures(&body.value) {
        return wrap(body);
    }
    let value = &body.value;
    if kind(value) == "captured" {
        let levels = value["value"].as_u64().ok_or(Fail::Unsupported)?;
        return captured(child(value, 0)?, levels.saturating_sub(1) as usize);
    }
    if !is_scalar(value) {
        return Err(Fail::Unsupported);
    }
    let mut args = Vec::with_capacity(children(value).len());
    for index in 0..children(value).len() {
        let part = child(value, index)?;
        args.push(if is_literal(&part) {
            part
        } else {
            enclosed(part, wrap)?
        });
    }
    let text = |key: &str| value[key].as_str().unwrap_or_default();
    Ok(nullable(node(
        kind(value),
        Value::Null,
        text("data_type"),
        text("name"),
        "",
        text("op"),
        args,
    )?))
}

pub(super) fn framed_name(table: &Value) -> &str {
    match kind(table) {
        "table" | "filtered_table" | "ALL" | "ALLSELECTED" | "reset_rows" | "selected_rows"
        | FRAMED | RANKED => table["name"].as_str().unwrap_or_default(),
        _ => "",
    }
}

pub(super) fn every_row(table: &Value, used: &[&Value]) -> Lowered<(Node, Vec<Node>)> {
    fn read<'a>(table: &'a Value, fields: &mut Vec<&'a Value>) {
        for part in children(table) {
            if framed_name(part).is_empty() {
                outer_free_fields(part, fields);
            }
        }
        if let Some(inner) = children(table).first() {
            read(inner, fields);
        }
    }
    fn planned(table: &Value, columns: &[Node]) -> Lowered<Node> {
        let base = |shape: &str| shaped("table_values", entity_of(table)?, shape, columns.to_vec());
        let shape = match kind(table) {
            "table" | "filtered_table" => "every",
            "ALL" | "reset_rows" => "every_all",
            "ALLSELECTED" | "selected_rows" => "every_selected",
            RANKED => {
                let inner = &children(table)[0];
                if kind(inner) == RANKED {
                    return Err(Fail::Unsupported);
                }
                let mut parts = vec![planned(inner, columns)?, child(table, 1)?];
                for order in &children(table)[2..] {
                    parts.push(node_from_value(match kind(order) {
                        "modify" => {
                            let key = row_predicate(&children(order)[0], true)?;
                            placed("descending", &key)?
                        }
                        _ => row_predicate(order, true)?,
                    })?);
                }
                return modified("top_values", "", parts);
            }
            _ => return Err(Fail::Unsupported),
        };
        let rows = base(shape)?;
        match children(table).first() {
            Some(test) if table["op"] == "" => {
                let test = node_from_value(row_predicate(test, true)?)?;
                modified("filter_values", "", vec![rows, test])
            }
            Some(_) => Err(Fail::Unsupported),
            None => Ok(rows),
        }
    }
    fn opened(table: &Value, filters: &mut Vec<Node>) -> Lowered<Value> {
        let mut table = table.clone();
        if kind(&table) == RANKED {
            table["children"][0] = opened(&children(&table)[0], filters)?;
        }
        if kind(&table) == FRAMED {
            for filter in &children(&table)[1..] {
                filters.push(node_from_value(filter.clone())?);
            }
            return Ok(children(&table)[0].clone());
        }
        Ok(table)
    }
    let mut filters = Vec::new();
    let table = opened(table, &mut filters)?;
    let mut fields = Vec::new();
    for value in used {
        outer_free_fields(value, &mut fields);
    }
    if kind(&table) == RANKED {
        for order in &children(&table)[2..] {
            outer_free_fields(
                if kind(order) == "modify" {
                    &children(order)[0]
                } else {
                    order
                },
                &mut fields,
            );
        }
    }
    read(&table, &mut fields);
    if fields.is_empty() {
        return Err(Fail::Unsupported);
    }
    let columns = fields
        .into_iter()
        .map(|field| node_from_value(field.clone()))
        .collect::<Lowered<Vec<_>>>()?;
    Ok((planned(&table, &columns)?, filters))
}

pub(super) fn top_value(rows: Node) -> Lowered<Node> {
    let [field]: [Value; 1] = row_columns(&rows.value)
        .try_into()
        .map_err(|_| Fail::Unsupported)?;
    let shown = modified("row_value", "", vec![node_from_value(field)?])?;
    let least = modified("min_values", "", vec![shown.clone(), rows.clone()])?;
    let most = modified("max_values", "", vec![shown, rows])?;
    when(binary("eq", least, most.clone())?, most, unavailable()?)
}

pub(super) fn present_in(value: &Node, table: &Value) -> Lowered<Node> {
    let [field]: [Value; 1] = row_columns(table)
        .try_into()
        .map_err(|_| Fail::Unsupported)?;
    if !measure(value) {
        return Err(Fail::Unsupported);
    }
    let shown = modified("row_value", "", vec![node_from_value(field)?])?;
    let sought = modified("outer_context", "", vec![value.clone()])?;
    let same = equal("eq", shown, sought)?;
    let rows = modified("filter_values", "", vec![rows_of(table, 0)?, same])?;
    modified("sum_values", "", vec![one()?, rows])
}

fn through(body: Node, from: &Node, to: &Node) -> Lowered<Node> {
    let simple = kind(&body.value) == "agg"
        && children(&body.value).len() == 1
        && matches!(body.value["name"].as_str(), Some("min" | "max"));
    let owner = match kind(&body.value) {
        "agg" => body.value["entity"].clone(),
        "conditional" => children(&body.value)[1]["entity"].clone(),
        _ => return Err(Fail::Unsupported),
    };
    let other = match (from.value["entity"] == owner, to.value["entity"] == owner) {
        (true, false) => to,
        (false, true) => from,
        _ => return Err(Fail::Unsupported),
    };
    if !simple {
        return counted_through(&body, &json!({"name":other.value["entity"]}));
    }
    let name = body.value["name"].as_str().ok_or(Fail::Unsupported)?;
    let linked = binary("eq", other.clone(), other.clone())?;
    let entity = body.value["entity"].as_str().ok_or(Fail::Unsupported)?;
    aggregate(name, entity, vec![child(&body.value, 0)?, linked])
}

pub(super) fn calculate(mut body: Node, filters: Vec<Node>) -> Lowered<Node> {
    if !measure(&body) {
        return Err(Fail::Unsupported);
    }
    let (crossed, filters): (Vec<_>, Vec<_>) = filters
        .into_iter()
        .partition(|filter| kind(&filter.value) == CROSSED);
    for link in &crossed {
        body = through(body, &child(&link.value, 0)?, &child(&link.value, 1)?)?;
    }
    if !crossed.is_empty() && filters.is_empty() {
        return Ok(body);
    }
    let framed = |filter: &Node| kind(&filter.value) == FRAMED;
    if let [frame] = filters.as_slice()
        && framed(frame)
        && kind(&children(&frame.value)[0]) == "reset_rows"
        && !children(&frame.value)[0]["op"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
    {
        let mut parts = children(&frame.value).iter().cloned();
        let dates = node_from_value(parts.next().ok_or(Fail::Unsupported)?)?;
        let rest = parts.map(node_from_value).collect::<Lowered<Vec<_>>>()?;
        return calculate(calculate(body, vec![dates])?, rest);
    }
    if filters.iter().any(framed) {
        return Err(Fail::Unsupported);
    }
    let (links, filters): (Vec<_>, Vec<_>) = filters
        .into_iter()
        .partition(|filter| kind(&filter.value) == LINKED);
    let (chained, mut filters): (Vec<_>, Vec<_>) = filters
        .into_iter()
        .partition(|filter| kind(&filter.value) == CHAINED);
    if let Some(chain) = chained.first() {
        if chained.len() > 1 || !links.is_empty() {
            return Err(Fail::Unsupported);
        }
        let inner = calculate(body, vec![child(&chain.value, 0)?])?;
        filters.push(child(&chain.value, 1)?);
        return calculate(inner, filters);
    }
    for filter in &mut filters {
        if planned(&filter.value)
            && let Some(entity) = row_table(&filter.value).and_then(Value::as_str)
        {
            let test = modified(AMONG, "", vec![filter.clone()])?;
            *filter = named("kept", entity, vec![test])?;
        }
    }
    let layers = layered(filters)?;
    enclosed(body, &|leaf| {
        let leaf = links.iter().try_fold(leaf, |body, link| {
            let args = vec![body, child(&link.value, 0)?, child(&link.value, 1)?];
            modified("use_relationship", "", args)
        })?;
        layers
            .iter()
            .try_fold(leaf, |body, filter| applied(body, &filter.value))
    })
}

pub(super) fn counted(rows: &Node) -> Lowered<Node> {
    match (kind(&rows.value), children(&rows.value)) {
        ("values", [_]) => distinct_values(child(&rows.value, 0)?),
        ("filtered_values", _) => applied(distinct_values(child(&rows.value, 1)?)?, &rows.value),
        ("cleared", [_]) => {
            let count = distinct_values(child(&rows.value, 0)?)?;
            modified("remove_filter", "", vec![count])
        }
        ("restored", [_]) => {
            let count = distinct_values(child(&rows.value, 0)?)?;
            modified("all_selected", "", vec![count])
        }
        _ => iterated("COUNTAX", &rows.value, true_node()?),
    }
}

pub(super) fn iterated(name: &str, table: &Value, operand: Node) -> Lowered<Node> {
    let entity = entity_of(table)?;
    if table["op"] != "" {
        return Err(Fail::Unsupported);
    }
    let rows = named("table", entity, Vec::new())?.value;
    let source = kind(table);
    let test = children(table).first();
    if let Some(test) = test.filter(|test| calculated(test)) {
        let body = iterated(name, &rows, operand)?;
        return match source {
            "filtered_table" => filter_aggregate(body, table),
            "reset_rows" => {
                let test = node_from_value(unwrap_outer(test))?;
                modified("reset_filter", "", vec![body, test])
            }
            _ => Err(Fail::Unsupported),
        };
    }
    let modifier = match source {
        "table" | "filtered_table" => {
            let predicate = test.map_or_else(true_node, |test| node_from_value(test.clone()))?;
            return row_aggregate(name, entity, operand, predicate);
        }
        "ALL" | "reset_rows" => "remove_filter",
        "ALLSELECTED" | "selected_rows" => "all_selected",
        _ => return Err(Fail::Unsupported),
    };
    let rows = match test {
        Some(test) => {
            named(
                "filtered_table",
                entity,
                vec![node_from_value(test.clone())?],
            )?
            .value
        }
        None => rows,
    };
    modified(modifier, "", vec![iterated(name, &rows, operand)?])
}

fn related_only(values: &[&Value]) -> Option<Value> {
    let mut fields = Vec::new();
    for value in values {
        outer_free_fields(value, &mut fields);
    }
    let related = fields.iter().all(|field| field["op"] == RELATED);
    let anchor = &fields.first()?["value"];
    (related && !anchor.is_null()).then(|| anchor.clone())
}

fn row_aggregate(name: &str, entity: &str, operand: Node, mut predicate: Node) -> Lowered<Node> {
    if let Some(anchor) = related_only(&[&operand.value, &predicate.value]) {
        let anchor = node_from_value(anchor)?;
        let own = binary("eq", anchor.clone(), anchor)?;
        predicate = and_filter(predicate, own)?;
    }
    let own = supported_scope(&operand.value, Some(entity)) && !calculated(&operand.value);
    let dated = scalar_type(&operand.value) == Some(ScalarType::Date);
    let operand = match name {
        "SUMX" | "AVERAGEX" if own && numeric(&operand) => operand,
        "MINX" | "MAXX" if own && (numeric(&operand) || dated) => operand,
        "COUNTAX" if is_literal(&operand) && operand.value["value"] == true => one()?,
        "COUNTAX" | "COUNTX" if own && is_field(&operand) => {
            predicate = and_filter(predicate, binary("ne", operand, blank()?)?)?;
            one()?
        }
        _ => return Err(Fail::Unsupported),
    };
    let function = match name {
        "MINX" => "min",
        "MAXX" => "max",
        "AVERAGEX" => "avg",
        _ => "sum",
    };
    aggregate(function, entity, vec![operand, predicate])
}

pub(super) fn looked_up(mut args: Vec<Node>) -> Lowered<Node> {
    let alternate = if args.len().is_multiple_of(2) {
        args.pop().filter(is_literal).ok_or(Fail::Unsupported)?
    } else {
        blank()?
    };
    let mut given = args.into_iter();
    let result = given.next().filter(is_field).ok_or(Fail::Unsupported)?;
    let mut tests = true_node()?;
    while let (Some(field), Some(value)) = (given.next(), given.next()) {
        if !is_field(&field) || field.value["entity"] != result.value["entity"] || !measure(&value)
        {
            return Err(Fail::Unsupported);
        }
        tests = and_filter(tests, equal("eq", field, value)?)?;
    }
    let found = modified("selected_value", "", vec![result, alternate])?;
    modified("reset_filter", "", vec![found, tests])
}
