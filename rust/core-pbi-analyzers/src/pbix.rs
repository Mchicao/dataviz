use crate::{Failure, INVALID, Result, contracts::python_repr, json_input, string, truthy};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

fn node_id(path: &[&str]) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(b"power_bi");
    for (idx, segment) in path.iter().enumerate() {
        if segment.is_empty() {
            return Err(Failure::Domain(
                "ValueError",
                format!("path segment #{idx} must be a non-empty string, got ''"),
            ));
        }
        hash.update(b"\x1f");
        hash.update(segment.as_bytes());
    }
    Ok(format!("sn_{}", hex::encode(&hash.finalize()[..8])))
}

fn node(
    id: String,
    kind: &str,
    tag: &str,
    name: &str,
    attributes: Value,
    raw: Value,
    children: Vec<Value>,
) -> Value {
    json!({"node_id": id, "kind": kind, "origin_kind": "power_bi", "origin_tag": tag,
           "name": name, "attributes": attributes, "raw_payload": raw, "children": children})
}

fn visual_type(visual: &Value) -> String {
    let config = &visual["config"];
    let parsed = config
        .as_str()
        .and_then(|text| json_input::parse_embedded(text.as_bytes()));
    let single = &parsed.as_ref().unwrap_or(config)["singleVisual"];
    single.get("visualType").map_or_else(String::new, |kind| {
        kind.as_str()
            .map_or_else(|| python_repr(kind), str::to_owned)
    })
}

fn embedded_json(text: &str) -> Result<Value> {
    let bytes = text.as_bytes();
    if !json_input::within_scan_budget(bytes) {
        return Err(INVALID);
    }
    let data = json_input::parse(bytes).map_err(|_| INVALID)?;
    if !json_input::within_tree_budget(&data) {
        return Err(INVALID);
    }
    Ok(data)
}

fn layout_json(text: &str) -> Result<Value> {
    let data = embedded_json(text)?;
    data.is_object().then_some(data).ok_or(INVALID)
}

fn label<'a>(value: &'a Value, fallback: &'a str) -> Result<&'a str> {
    match value {
        Value::Null => Ok(fallback),
        Value::String(s) if s.is_empty() => Ok(fallback),
        Value::String(s) if s.len() <= 1024 && !s.contains('\0') => Ok(s),
        _ => Err(INVALID),
    }
}

fn geometry(source: &Value, keys: &[&str]) -> Result<Value> {
    let mut output = json!({});
    for &key in keys {
        if let Some(value) = source.get(key) {
            let n = value.as_f64().ok_or(INVALID)?;
            if !n.is_finite() || (matches!(key, "width" | "height") && n <= 0.0) {
                return Err(INVALID);
            }
            output[key] = value.clone();
        }
    }
    Ok(output)
}

fn identifier(value: &Value) -> Option<&str> {
    label(value, "")
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn sources(query: &Value) -> Option<HashMap<&str, &str>> {
    let mut result = HashMap::new();
    if let Some(from) = query.get("From") {
        for entry in from.as_array()? {
            if entry.get("Type").is_some_and(|kind| kind != 0)
                || result
                    .insert(identifier(&entry["Name"])?, identifier(&entry["Entity"])?)
                    .is_some()
            {
                return None;
            }
        }
    }
    Some(result)
}

fn identity<'a>(body: &'a Value, aliases: &HashMap<&str, &'a str>) -> Option<(&'a str, &'a str)> {
    let source = &body["Expression"]["SourceRef"];
    let entity = match (source.get("Source"), source.get("Entity")) {
        (Some(alias), None) => *aliases.get(identifier(alias)?)?,
        (None, Some(entity)) => identifier(entity)?,
        _ => return None,
    };
    Some((entity, identifier(&body["Property"])?))
}

fn projection(item: &Value, aliases: &HashMap<&str, &str>) -> Option<Value> {
    let (kind, body, aggregate) = match (
        item.get("Column"),
        item.get("Measure"),
        item.get("Aggregation"),
    ) {
        (Some(column), None, None) => ("Column", column, None),
        (None, Some(measure), None) => ("Measure", measure, None),
        (None, None, Some(agg)) => {
            let operation = match agg["Function"].as_u64()? {
                0 => "sum",
                1 => "avg",
                2 => "count_distinct",
                3 => "min",
                4 => "max",
                5 => "count",
                _ => return None,
            };
            ("Column", &agg["Expression"]["Column"], Some(operation))
        }
        _ => return None,
    };
    let (entity, property) = identity(body, aliases)?;
    Some(json!({"kind":kind, "entity":entity, "property":property, "aggregation":aggregate}))
}

fn projection_indexes(binding: &Value, count: usize) -> Option<HashSet<usize>> {
    let mut indexes = HashSet::new();
    for axis in ["Primary", "Secondary"] {
        let Some(group) = binding.get(axis) else {
            continue;
        };
        for grouping in group["Groupings"].as_array()? {
            for value in grouping["Projections"].as_array()? {
                let index = usize::try_from(value.as_u64()?).ok()?;
                if index >= count {
                    return None;
                }
                indexes.insert(index);
            }
        }
    }
    (!indexes.is_empty()).then_some(indexes)
}

fn bindings(single: &Value, query: &Value, binding: Option<&Value>) -> Option<Vec<Value>> {
    let aliases = sources(query)?;
    let select = query["Select"].as_array()?;
    let indexes = match binding {
        Some(value) => Some(projection_indexes(value, select.len())?),
        None => None,
    };
    let mut fields = HashMap::new();
    for (index, item) in select.iter().enumerate() {
        if fields.insert(identifier(&item["Name"])?, index).is_some() {
            return None;
        }
    }
    let mut output = Vec::new();
    let mut used = HashSet::new();
    for (role, items) in single["projections"].as_object()? {
        if role.is_empty() || role.len() > 64 || !role.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        let items = items.as_array()?;
        let active = items.iter().any(|item| item["active"] == true);
        for item in items {
            let index = fields.get(identifier(&item["queryRef"])?);
            if let Some(indexes) = &indexes {
                if !index.is_some_and(|idx| indexes.contains(idx)) {
                    continue;
                }
            } else if item["active"] == false || (active && item["active"] != true) {
                continue;
            }
            if output.len() >= 256 {
                return None;
            }
            let index = *index?;
            used.insert(index);
            let mut binding = projection(&select[index], &aliases)?;
            binding["role"] = json!(role);
            output.push(binding);
        }
    }
    indexes
        .is_none_or(|indexes| indexes == used)
        .then_some(output)
}

fn order_by(query: &Value, bindings: &[Value]) -> Option<Vec<Value>> {
    let aliases = sources(query)?;
    let mut seen = HashSet::new();
    let mut keys = Vec::new();
    for item in query["OrderBy"].as_array()? {
        let direction = match item["Direction"].as_u64()? {
            1 => "asc",
            2 => "desc",
            _ => return None,
        };
        let field = projection(&item["Expression"], &aliases)?;
        let index = bindings.iter().position(|binding| {
            ["kind", "entity", "property", "aggregation"]
                .iter()
                .all(|key| binding[*key] == field[*key])
        })?;
        if !seen.insert(index) {
            return None;
        }
        keys.push(json!({"index": index, "direction": direction}));
    }
    Some(keys)
}

fn data_reduction(binding: &Value) -> Option<Value> {
    let reduction = binding.get("DataReduction")?;
    let primary = reduction["Primary"]
        .as_object()
        .filter(|map| map.len() == 1);
    let (algorithm, count) =
        primary
            .and_then(|map| map.iter().next())
            .map_or(("unsupported", None), |(name, body)| {
                let algorithm = match name.as_str() {
                    "Top" => "top",
                    "Bottom" => "bottom",
                    "Sample" => "sample",
                    "Window" => "window",
                    "BinnedLineSample" => "binned_line_sample",
                    "OverlappingPointsSample" => "overlapping_points_sample",
                    _ => "unsupported",
                };
                match body.get("Count") {
                    None => (algorithm, None),
                    Some(count) => count
                        .as_u64()
                        .filter(|n| (1..=30_000).contains(n))
                        .map_or(("unsupported", None), |n| (algorithm, Some(n))),
                }
            });
    let secondary = binding.get("Secondary").is_some() || reduction.get("Secondary").is_some();
    Some(json!({"algorithm": algorithm, "count": count, "secondary": secondary}))
}

fn filter_column<'a>(
    target: &'a Value,
    aliases: &HashMap<&str, &'a str>,
) -> Option<(&'a str, &'a str)> {
    let column = &target["Column"];
    let (entity, property) = identity(column, aliases)?;
    (target.as_object()?.len() == 1
        && column.as_object()?.len() == 2
        && column["Expression"].as_object()?.len() == 1
        && column["Expression"]["SourceRef"].as_object()?.len() == 1
        && property.trim() == property)
        .then_some((entity, property))
}

fn filter_operand(value: &Value, depth: u8) -> Option<Value> {
    if depth > 4 || value.as_object()?.len() != 1 {
        return None;
    }
    if let Some(literal) = value.get("Literal") {
        let token = literal.get("Value")?;
        if literal.as_object()?.len() != 1 {
            return None;
        }
        if token.is_null() || token.is_boolean() || token.as_f64().is_some_and(f64::is_finite) {
            return Some(value.clone());
        }
        let token = token.as_str()?;
        return (token.len() <= 4096
            && !token.contains('\0')
            && (matches!(token, "true" | "false" | "null")
                || (token.len() >= 2 && token.starts_with('\'') && token.ends_with('\''))
                || token
                    .strip_suffix('L')
                    .is_some_and(|s| s.parse::<i64>().is_ok())
                || token
                    .strip_suffix(['D', 'M'])
                    .is_some_and(|s| s.parse::<f64>().is_ok_and(f64::is_finite))))
        .then(|| value.clone());
    }
    if value["Now"].as_object().is_some_and(|map| map.is_empty()) {
        return Some(json!({"Now":{}}));
    }
    let (kind, body) = value.as_object()?.iter().next()?;
    let unit = body["TimeUnit"].as_u64().filter(|unit| *unit <= 3)?;
    let expression = filter_operand(&body["Expression"], depth + 1)?;
    match kind.as_str() {
        "DateSpan" if body.as_object()?.len() == 2 => {
            Some(json!({"DateSpan":{"Expression":expression,"TimeUnit":unit}}))
        }
        "DateAdd" if body.as_object()?.len() == 3 => {
            let amount = body["Amount"].as_i64()?;
            Some(json!({"DateAdd":{"Expression":expression,"TimeUnit":unit,"Amount":amount}}))
        }
        _ => None,
    }
}

fn filter_atom(
    condition: &Value,
    aliases: &HashMap<&str, &str>,
    card: Option<(&str, &str)>,
) -> Option<Value> {
    let negated = condition.get("Not").is_some();
    let predicate = if negated {
        if condition["Not"].as_object()?.len() != 1 {
            return None;
        }
        &condition["Not"]["Expression"]
    } else {
        condition
    };
    if predicate.as_object()?.len() != 1 {
        return None;
    }
    let (kind, body) = predicate.as_object()?.iter().next()?;
    let target = match kind.as_str() {
        "In" if body.as_object()?.len() == 2 && body["Expressions"].as_array()?.len() == 1 => {
            &body["Expressions"][0]
        }
        "Between" if !negated && body.as_object()?.len() == 3 => &body["Expression"],
        "Comparison"
            if body.as_object()?.len() == 3
                && matches!(body["ComparisonKind"].as_u64()?, 0 | 1 | 3)
                && (!negated || body["ComparisonKind"] == 0) =>
        {
            &body["Left"]
        }
        "Contains" | "StartsWith" if body.as_object()?.len() == 2 => &body["Left"],
        _ => return None,
    };
    let (entity, property) = filter_column(target, aliases)?;
    if card.is_some_and(|field| field != (entity, property)) {
        return None;
    }
    let column = json!({"Column":{"Expression":{"SourceRef":{"Source":"f"}},"Property":property}});
    let mut clean = match kind.as_str() {
        "In" => {
            let rows = body["Values"].as_array()?;
            if rows.is_empty() || rows.len() > 10_000 {
                return None;
            }
            let mut values = Vec::with_capacity(rows.len());
            for row in rows {
                let [entry] = row.as_array()?.as_slice() else {
                    return None;
                };
                entry.get("Literal")?;
                values.push(json!([filter_operand(entry, 0)?]));
            }
            if negated
                && values.len() == 1
                && (values[0][0]["Literal"]["Value"].is_null()
                    || values[0][0]["Literal"]["Value"] == "null")
            {
                json!({"Comparison":{"ComparisonKind":0,"Left":column,"Right":{"Literal":{"Value":"null"}}}})
            } else {
                json!({"In":{"Expressions":[column],"Values":values}})
            }
        }
        "Between" => json!({"Between":{"Expression":column,
            "LowerBound":filter_operand(&body["LowerBound"], 0)?,
            "UpperBound":filter_operand(&body["UpperBound"], 0)?}}),
        _ => {
            body["Right"].get("Literal")?;
            let mut result = json!({"Left":column,"Right":filter_operand(&body["Right"], 0)?});
            if kind == "Comparison" {
                result["ComparisonKind"] = json!(body["ComparisonKind"].as_u64()?);
            }
            json!({(kind):result})
        }
    };
    if negated {
        clean = json!({"Not":{"Expression":clean}});
    }
    Some(
        json!({"field":{"Column":{"Expression":{"SourceRef":{"Entity":entity}},"Property":property}},
        "filter":{"From":[{"Name":"f","Entity":entity,"Type":0}],"Where":[{"Condition":clean}]}}),
    )
}

fn projected_descriptor(query: &Value, card: Option<(&str, &str)>) -> Option<Value> {
    let (table, column) = if let Some(target) = query.get("target") {
        let identity = (
            identifier(&target["table"])?,
            identifier(&target["column"])?,
        );
        if target.as_object()?.len() != 2 || card.is_some_and(|other| other != identity) {
            return None;
        }
        identity
    } else {
        card?
    };
    let mut result = json!({"target":{"table":table,"column":column}});
    let kind = query.get("filterType").or_else(|| query.get("type"))?;
    if kind == 0 || kind == "Advanced" || kind == "advanced" {
        if query.get("value").is_some()
            || query.get("timeUnitType").is_some()
            || query.get("includeToday").is_some()
            || query.get("timeUnitsCount").is_some()
        {
            return None;
        }
        match (query.get("operator"), query.get("conditions")) {
            (Some(op), None) if op == "IsNotBlank" => {}
            (None, Some(conditions)) if conditions == &json!([{"operator":"IsNotBlank"}]) => {}
            _ => return None,
        }
        result["filterType"] = json!(0);
        result["operator"] = json!("IsNotBlank");
    } else if (kind == 4 || kind == "RelativeDate") && query.get("conditions").is_none() {
        let op = &query["operator"];
        if !matches!(op.as_str(), Some("InLast" | "InThis" | "InNext"))
            && !matches!(op.as_u64(), Some(0..=2))
        {
            return None;
        }
        result["filterType"] = json!(4);
        result["operator"] = op.clone();
        result["timeUnitsCount"] = json!(query["timeUnitsCount"].as_u64()?);
        result["timeUnitType"] = json!(query["timeUnitType"].as_u64()?);
        result["includeToday"] = json!(query["includeToday"].as_bool()?);
    } else {
        return None;
    }
    if let Some(schema) = query.get("$schema") {
        let suffix = if result["filterType"] == 4 {
            "#relativeDate"
        } else {
            "#advanced"
        };
        if !schema.as_str()?.ends_with(suffix) {
            return None;
        }
    }
    Some(result)
}

fn projected_filters(query: &Value, owner: Option<&Value>) -> Option<Vec<Value>> {
    let aliases = sources(query)?;
    let mut card = None;
    if let Some(owner) = owner {
        if owner["type"] == "RelativeTime"
            || owner.get("anchorDate").is_some()
            || owner.get("anchor").is_some()
        {
            return None;
        }
        for field in ["field", "expression"]
            .iter()
            .filter_map(|key| owner.get(*key))
        {
            let target = filter_column(field, &aliases)?;
            if card.is_some_and(|other| other != target) {
                return None;
            }
            card = Some(target);
        }
    }
    if query.get("anchorDate").is_some() || query.get("anchor").is_some() {
        return None;
    }
    if ["operator", "conditions", "timeUnitType", "includeToday"]
        .iter()
        .any(|key| query.get(*key).is_some())
    {
        if query.get("Where").is_some() {
            return None;
        }
        return Some(vec![projected_descriptor(query, card)?]);
    }
    let mut result = Vec::new();
    for clause in query["Where"].as_array()? {
        let mut pending = vec![&clause["Condition"]];
        while let Some(condition) = pending.pop() {
            if condition.as_object()?.len() != 1 || pending.len() > 32 || result.len() >= 256 {
                return None;
            }
            if let Some(and) = condition.get("And") {
                if and.as_object()?.len() != 2 {
                    return None;
                }
                pending.push(&and["Right"]);
                pending.push(&and["Left"]);
            } else {
                result.push(filter_atom(condition, &aliases, card)?);
            }
        }
    }
    (!result.is_empty()).then_some(result)
}

fn append_filters(
    owner: &Value,
    id: &str,
    queries: &[&Value],
    children: &mut Vec<Value>,
) -> Result<()> {
    let parsed;
    let mut filters = Vec::new();
    let raw = match &owner["filters"] {
        Value::String(text) if !text.is_empty() => {
            parsed = embedded_json(text)?;
            &parsed
        }
        Value::Null | Value::String(_) => &Value::Null,
        value => value,
    };
    let mut seen = HashSet::new();
    let mut append = |query: &Value, owner: Option<&Value>| {
        let projected =
            projected_filters(query, owner).unwrap_or_else(|| vec![json!({"filter":{}})]);
        for filter in projected {
            if seen.insert(filter.to_string()) {
                filters.push(filter);
            }
        }
    };
    if !raw.is_null() {
        for filter in crate::array(raw)? {
            if let Some(query) = filter.get("filter").filter(|value| !value.is_null()) {
                append(query, Some(filter));
            } else if [
                "Where",
                "operator",
                "conditions",
                "timeUnitType",
                "includeToday",
            ]
            .iter()
            .any(|key| filter.get(*key).is_some())
            {
                append(filter, Some(filter));
            }
        }
    }
    for query in queries {
        if query
            .get("Where")
            .is_some_and(|value| value.as_array().is_none_or(|rows| !rows.is_empty()))
        {
            append(query, None);
        }
    }
    for (index, filter) in filters.into_iter().enumerate() {
        children.push(node(
            node_id(&[id, "filter", &index.to_string()])?,
            "filter",
            "filter",
            "Filter",
            json!({}),
            filter,
            vec![],
        ));
    }
    Ok(())
}

fn text_box_title(single: &Value) -> Option<String> {
    let paragraphs = single["objects"]["general"][0]["properties"]["paragraphs"].as_array()?;
    let mut title = String::new();
    for paragraph in paragraphs {
        if !title.is_empty() {
            title.push('\n');
        }
        for run in paragraph["textRuns"].as_array()? {
            let text = run["value"].as_str()?;
            if title.len() + text.len() > 4096 || text.contains('\0') {
                return None;
            }
            title.push_str(text);
        }
    }
    Some(title.trim().to_owned())
}

fn literal(value: &Value) -> Option<&str> {
    value["expr"]["Literal"]["Value"].as_str()
}

fn literal_text(value: &Value) -> Option<String> {
    let inner = literal(value)?.strip_prefix('\'')?.strip_suffix('\'')?;
    (inner.len() <= 1024 && !inner.contains('\0')).then(|| inner.replace("''", "'"))
}

fn button_text(single: &Value) -> Option<String> {
    let mut show = false;
    let mut text = None;
    for entry in single["objects"]["text"].as_array()? {
        if entry
            .get("selector")
            .is_some_and(|selector| selector["id"] != "default")
        {
            continue;
        }
        let properties = &entry["properties"];
        if let Some(value) = literal(&properties["show"]) {
            show = value == "true";
        }
        if let Some(value) = literal_text(&properties["text"]) {
            text = Some(value);
        }
    }
    text.filter(|value| show && !value.trim().is_empty())
}

fn bound_chart_title(fields: &[Value]) -> Option<String> {
    let property = |role: &str| {
        let mut matches = fields.iter().filter(|field| field["role"] == role);
        let name = matches.next()?["property"].as_str()?;
        matches.next().is_none().then_some(name)
    };
    let value = property("Y")?;
    let category = property("Category")?;
    if fields.iter().any(|field| field["role"] == "Y2") {
        return Some(format!("{value} / {} · {category}", property("Y2")?));
    }
    Some(format!("{value} · {category}"))
}

fn visual_title(single: &Value, kind: &str) -> Option<String> {
    if kind == "textbox"
        && let Some(body) = text_box_title(single).filter(|title| !title.is_empty())
    {
        return Some(body);
    }
    if kind == "actionButton" {
        return button_text(single);
    }
    if matches!(kind, "shape" | "basicShape") {
        return None;
    }
    let properties = &single["vcObjects"]["title"][0]["properties"];
    if properties["show"]["expr"]["Literal"]["Value"] == "false" {
        return None;
    }
    let literal = identifier(&properties["text"]["expr"]["Literal"]["Value"])?;
    Some(
        literal
            .strip_prefix('\'')?
            .strip_suffix('\'')?
            .replace("''", "'"),
    )
}

const TOOLTIP_PAGE: i64 = 1;
const UNSUPPORTED_STATE: &str = "bookmark state is not supported";
const DATA_STATE: &str = "bookmark changes data state";
const DISPLAY_STATE: &str = "bookmark changes display state";
const MISSING_PAGE: &str = "bookmark page is missing";

struct Section {
    kind: i64,
    drillthrough: Option<Vec<Value>>,
}

struct Report<'a> {
    sections: HashMap<String, Section>,
    bookmarks: &'a Value,
}

fn embedded(value: &Value) -> Option<std::borrow::Cow<'_, Value>> {
    match value {
        Value::String(text) if text.is_empty() => Some(std::borrow::Cow::Owned(Value::Null)),
        Value::String(text) => embedded_json(text).ok().map(std::borrow::Cow::Owned),
        value => Some(std::borrow::Cow::Borrowed(value)),
    }
}

fn drillthrough_fields(page: &Value) -> Option<Vec<Value>> {
    let filters = embedded(&page["filters"])?;
    let mut fields = Vec::new();
    for filter in filters.as_array().map(Vec::as_slice).unwrap_or_default() {
        if filter["howCreated"].as_u64() != Some(5) {
            continue;
        }
        let column = &filter["expression"]["Column"];
        let field = json!({
            "entity": identifier(&column["Expression"]["SourceRef"]["Entity"])?,
            "property": identifier(&column["Property"])?,
        });
        if !fields.contains(&field) {
            fields.push(field);
        }
    }
    Some(fields)
}

fn section(page: &Value) -> Section {
    let kind = embedded(&page["config"])
        .and_then(|config| config["type"].as_i64())
        .unwrap_or(0);
    Section {
        kind,
        drillthrough: drillthrough_fields(page),
    }
}

fn find_bookmark<'a>(items: &'a Value, name: &str, depth: usize) -> Option<&'a Value> {
    if depth > 8 {
        return None;
    }
    for item in items.as_array()? {
        if item["name"].as_str() == Some(name) {
            return Some(item);
        }
        if let Some(found) = find_bookmark(&item["children"], name, depth + 1) {
            return Some(found);
        }
    }
    None
}

fn neutral_filters(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Object(groups) => groups.values().all(|items| {
            items.as_array().is_some_and(|items| {
                items
                    .iter()
                    .all(|item| item.is_object() && item.get("filter").is_none_or(Value::is_null))
            })
        }),
        _ => false,
    }
}

fn empty_object(value: &Value) -> bool {
    value.as_object().is_some_and(|map| map.is_empty())
}

fn visual_state(
    visual: &Value,
    data: bool,
    display: bool,
) -> std::result::Result<(), &'static str> {
    for (key, value) in visual.as_object().ok_or(UNSUPPORTED_STATE)? {
        match key.as_str() {
            "filters" if data && !neutral_filters(value) => return Err(DATA_STATE),
            "filters" => {}
            "singleVisual" => {
                for (name, item) in value.as_object().ok_or(UNSUPPORTED_STATE)? {
                    match name.as_str() {
                        "visualType" => {}
                        "objects" if empty_object(item) => {}
                        "objects" | "display" if display => return Err(DISPLAY_STATE),
                        "objects" | "display" => {}
                        "activeProjections" | "orderBy" | "expansionStates" if data => {
                            return Err(DATA_STATE);
                        }
                        "activeProjections" | "orderBy" | "expansionStates" => {}
                        _ => return Err(UNSUPPORTED_STATE),
                    }
                }
            }
            _ => return Err(UNSUPPORTED_STATE),
        }
    }
    Ok(())
}

fn bookmark_target(
    bookmark: &Value,
    sections: &HashMap<String, Section>,
) -> std::result::Result<Option<String>, &'static str> {
    if bookmark.get("children").is_some() {
        return Err(UNSUPPORTED_STATE);
    }
    let state = bookmark["explorationState"]
        .as_object()
        .ok_or(UNSUPPORTED_STATE)?;
    let options = &bookmark["options"];
    let data = options["suppressData"] != true;
    let display = options["suppressDisplay"] != true;
    for (key, value) in state {
        match key.as_str() {
            "version" | "activeSection" => {}
            "filters" if data && !neutral_filters(value) => return Err(DATA_STATE),
            "filters" => {}
            "objects" => {
                let filter_pane_only = value.as_object().is_some_and(|objects| {
                    objects.iter().all(|(name, item)| {
                        name == "merge"
                            && item
                                .as_object()
                                .is_some_and(|merge| merge.keys().all(|key| key == "outspacePane"))
                    })
                });
                if display && !filter_pane_only {
                    return Err(DISPLAY_STATE);
                }
            }
            "sections" => {
                for (name, entry) in value.as_object().ok_or(UNSUPPORTED_STATE)? {
                    if !sections.contains_key(name) {
                        return Err(MISSING_PAGE);
                    }
                    for (part, item) in entry.as_object().ok_or(UNSUPPORTED_STATE)? {
                        match part.as_str() {
                            "visualContainers" => {
                                for visual in item.as_object().ok_or(UNSUPPORTED_STATE)?.values() {
                                    visual_state(visual, data, display)?;
                                }
                            }
                            "filters" if data && !neutral_filters(item) => return Err(DATA_STATE),
                            "filters" => {}
                            "visualContainerGroups" if display && !empty_object(item) => {
                                return Err(DISPLAY_STATE);
                            }
                            "visualContainerGroups" => {}
                            _ => return Err(UNSUPPORTED_STATE),
                        }
                    }
                }
            }
            _ => return Err(UNSUPPORTED_STATE),
        }
    }
    if options["suppressActiveSection"] == true {
        return Ok(None);
    }
    let target = state
        .get("activeSection")
        .and_then(Value::as_str)
        .ok_or(MISSING_PAGE)?;
    match sections.get(target) {
        Some(section) if section.kind != TOOLTIP_PAGE => Ok(Some(target.to_owned())),
        _ => Err(MISSING_PAGE),
    }
}

fn visual_action(single: &Value, report: &Report) -> Option<Value> {
    let mut properties = serde_json::Map::new();
    for entry in single["vcObjects"]["visualLink"].as_array()? {
        if entry.get("selector").is_none()
            && let Some(map) = entry["properties"].as_object()
        {
            properties.extend(map.iter().map(|(key, value)| (key.clone(), value.clone())));
        }
    }
    if properties.get("show").and_then(literal) != Some("true") {
        return None;
    }
    let action = |kind: &str, target: Option<&str>, fields: Vec<Value>, reason: Option<&str>| {
        Some(json!({"kind": kind, "target_page": target, "fields": fields, "reason": reason}))
    };
    let destination = |key: &str| properties.get(key).and_then(literal_text);
    let Some(kind) = properties.get("type").and_then(literal_text) else {
        return action(
            "unsupported",
            None,
            vec![],
            Some("action type is not a literal"),
        );
    };
    match kind.as_str() {
        "Back" => action("back", None, vec![], None),
        "PageNavigation" => match destination("navigationSection") {
            Some(target)
                if report
                    .sections
                    .get(&target)
                    .is_some_and(|section| section.kind != TOOLTIP_PAGE) =>
            {
                action("page", Some(target.as_str()), vec![], None)
            }
            _ => action("page", None, vec![], Some("navigation page is missing")),
        },
        "Drillthrough" => {
            let target = destination("drillthroughSection");
            match target.as_ref().and_then(|name| report.sections.get(name)) {
                None => action(
                    "drillthrough",
                    None,
                    vec![],
                    Some("drillthrough page is missing"),
                ),
                Some(Section {
                    drillthrough: None, ..
                }) => action(
                    "drillthrough",
                    None,
                    vec![],
                    Some("drillthrough field is not supported"),
                ),
                Some(Section {
                    drillthrough: Some(fields),
                    ..
                }) if fields.is_empty() => action(
                    "drillthrough",
                    None,
                    vec![],
                    Some("drillthrough page has no drillthrough fields"),
                ),
                Some(Section {
                    drillthrough: Some(fields),
                    ..
                }) => action("drillthrough", target.as_deref(), fields.clone(), None),
            }
        }
        "Bookmark" => match destination("bookmark")
            .and_then(|name| find_bookmark(report.bookmarks, &name, 0))
            .map(|bookmark| bookmark_target(bookmark, &report.sections))
        {
            None => action("bookmark", None, vec![], Some("bookmark is missing")),
            Some(Err(reason)) => action("bookmark", None, vec![], Some(reason)),
            Some(Ok(target)) => action("bookmark", target.as_deref(), vec![], None),
        },
        "WebUrl" => action(
            "web_url",
            None,
            vec![],
            Some("external actions are not supported"),
        ),
        _ => action(
            "unsupported",
            None,
            vec![],
            Some("action type is not supported"),
        ),
    }
}

fn report_visual(
    visual: &Value,
    page_id: &str,
    index: usize,
    ids: &mut HashSet<String>,
    report: &Report,
) -> Result<Value> {
    if !visual.is_object() {
        return Err(INVALID);
    }
    let parsed;
    let config = match &visual["config"] {
        Value::String(text) => {
            parsed = layout_json(text)?;
            &parsed
        }
        config @ (Value::Object(_) | Value::Null) => config,
        _ => return Err(INVALID),
    };
    let fallback = format!("visual_{index}");
    let id = label(&config["name"], &fallback)?;
    if ids.len() >= 10_000 || !ids.insert(format!("{page_id}::{id}")) {
        return Err(INVALID);
    }
    let single = &config["singleVisual"];
    let kind = if config["singleVisualGroup"].is_object() && single.is_null() {
        "visualGroup"
    } else {
        label(&single["visualType"], "")?
    };
    let mut text = visual_title(single, kind);
    let mut position = geometry(visual, &["x", "y", "width", "height", "z", "tabOrder"])?;
    let parent = label(&config["parentGroupName"], "")?;
    if !parent.is_empty() {
        position["parentGroupName"] = json!(parent);
    }
    if let Some(action) = visual_action(single, report) {
        position["pbix_action"] = action;
    }
    let parsed;
    let data = match &visual["query"] {
        Value::String(text) if !text.is_empty() => {
            parsed = layout_json(text)?;
            &parsed
        }
        value => value,
    };
    let shape = &data["Commands"][0]["SemanticQueryDataShapeCommand"];
    let command = &shape["Query"];
    let prototype = &single["prototypeQuery"];
    if single.get("projections").is_some() {
        let query = if command.is_null() {
            prototype
        } else {
            command
        };
        let fields = bindings(single, query, shape.get("Binding")).unwrap_or_default();
        let title = &single["vcObjects"]["title"][0]["properties"];
        if text.is_none()
            && kind.ends_with("Chart")
            && title["text"].is_null()
            && title["show"]["expr"]["Literal"]["Value"] != "false"
        {
            text = bound_chart_title(&fields);
        }
        let sort = if command.get("OrderBy").is_some() {
            command
        } else {
            prototype
        };
        if sort
            .get("OrderBy")
            .is_some_and(|items| !items.as_array().is_some_and(Vec::is_empty))
        {
            position["pbix_order_by"] = order_by(sort, &fields).map_or(Value::Null, Value::Array);
        }
        position["pbix_bindings"] = Value::Array(fields);
        if let Some(reduction) = shape.get("Binding").and_then(data_reduction) {
            position["pbix_data_reduction"] = reduction;
        }
    }
    let visual_id = node_id(&["pbix_section", page_id, "visual", id])?;
    let mut filters = Vec::new();
    append_filters(visual, &visual_id, &[prototype, command], &mut filters)?;
    Ok(node(
        visual_id,
        "visual",
        "visual",
        text.as_deref()
            .filter(|value| !value.is_empty())
            .unwrap_or(if kind.is_empty() { id } else { kind }),
        json!({"visual_type":kind, "visual_id":id}),
        position,
        filters,
    ))
}

fn resolve_groups(visuals: &mut [Value]) -> Result<()> {
    let mut groups = HashMap::new();
    for visual in visuals.iter() {
        if visual["attributes"]["visual_type"] == "visualGroup" {
            let position = &visual["raw_payload"];
            groups.insert(
                string(&visual["attributes"]["visual_id"])?.to_owned(),
                (
                    position["x"].as_f64().unwrap_or_default(),
                    position["y"].as_f64().unwrap_or_default(),
                    position["parentGroupName"].as_str().map(str::to_owned),
                ),
            );
        }
    }
    for visual in visuals {
        let position = &mut visual["raw_payload"];
        let Some(mut parent) = position["parentGroupName"].as_str() else {
            continue;
        };
        let mut x = position["x"].as_f64().unwrap_or_default();
        let mut y = position["y"].as_f64().unwrap_or_default();
        let mut depth = 0;
        loop {
            if depth >= 64 {
                return Err(INVALID);
            }
            let (dx, dy, next) = groups.get(parent).ok_or(INVALID)?;
            x += dx;
            y += dy;
            if !x.is_finite() || !y.is_finite() {
                return Err(INVALID);
            }
            let Some(next) = next else { break };
            parent = next;
            depth += 1;
        }
        position["x"] = json!(x);
        position["y"] = json!(y);
    }
    Ok(())
}

fn project_report(payload: &Value) -> Result<Value> {
    let data = layout_json(string(&payload["layout_json"])?)?;
    let sections = crate::array(&data["sections"])?;
    let config = embedded(&data["config"]).unwrap_or(std::borrow::Cow::Owned(Value::Null));
    let mut context = Report {
        sections: HashMap::new(),
        bookmarks: &config["bookmarks"],
    };
    for (index, page) in sections.iter().enumerate() {
        let fallback = format!("section_{index}");
        if let Ok(id) = label(&page["name"], &fallback) {
            context
                .sections
                .entry(id.to_owned())
                .or_insert_with(|| section(page));
        }
    }
    let mut pages = Vec::new();
    let mut page_ids = HashSet::new();
    let mut visual_ids = HashSet::new();
    for (index, page) in sections.iter().enumerate() {
        let fallback = format!("section_{index}");
        let id = label(&page["name"], &fallback)?;
        if !page.is_object() || !page_ids.insert(id.to_owned()) {
            return Err(INVALID);
        }
        let mut attrs = geometry(page, &["width", "height"])?;
        attrs["page_id"] = json!(id);
        let mut visuals = Vec::new();
        if let Some(containers) = page.get("visualContainers") {
            for (ordinal, visual) in crate::array(containers)?.iter().enumerate() {
                visuals.push(report_visual(
                    visual,
                    id,
                    ordinal,
                    &mut visual_ids,
                    &context,
                )?);
            }
            resolve_groups(&mut visuals)?;
        }
        let page_id = node_id(&["pbix_section", id])?;
        append_filters(page, &page_id, &[], &mut visuals)?;
        pages.push(node(
            page_id,
            "page",
            "page",
            label(&page["displayName"], id)?,
            attrs,
            Value::Null,
            visuals,
        ));
    }
    if visual_ids.is_empty() {
        return Err(INVALID);
    }
    let report_id = node_id(&["pbix", "report_layout"])?;
    append_filters(&data, &report_id, &[], &mut pages)?;
    let report = node(
        report_id,
        "datasource",
        "report_layout",
        "ReportLayout",
        json!({"format":"layout"}),
        Value::Null,
        pages,
    );
    let name = string(&payload["name"])?;
    Ok(node(
        node_id(&["pbix", name])?,
        "document",
        "pbix",
        name,
        json!({"format":"pbix", "mode":"layout_only"}),
        Value::Null,
        vec![report],
    ))
}

pub fn report_layout(payload: &Value) -> Result<Value> {
    project_report(payload)
        .map_err(|_| Failure::Domain("ValueError", "Unsupported PBIX report layout".into()))
}

#[test]
fn projects_scoped_filters_without_leaking_raw_metadata_or_dropping_conjuncts() {
    let query = |alias: &str| {
        let column =
            json!({"Column":{"Expression":{"SourceRef":{"Source":alias}},"Property":"Day"}});
        let present = json!({"Not":{"Expression":{"In":{"Expressions":[column],"Values":[[{"Literal":{"Value":"null"}}]]}}}});
        let bounds = json!({"Between":{"Expression":column,
            "LowerBound":{"DateSpan":{"TimeUnit":0,"Expression":{"DateAdd":{"Amount":-2,"TimeUnit":0,
                "Expression":{"DateAdd":{"Amount":1,"TimeUnit":0,"Expression":{"Now":{}}}}}}}},
            "UpperBound":{"DateSpan":{"TimeUnit":0,"Expression":{"Now":{}}}}}});
        json!({"From":[{"Name":alias,"Entity":"Calendar","Type":0}],
            "Where":[{"Condition":{"And":{"Left":present,"Right":bounds}}}]})
    };
    let card = json!({"filter":query("owner"),"displayName":"redact-me"});
    let mut mixed = query("page");
    mixed["Where"][0]["Condition"]["And"]["Right"] = json!({"Unsupported":"redact-me"});
    let layout = json!({"filters":[card],"sections":[{"name":"p","filters":[{"filter":mixed}],
        "visualContainers":[{"filters":[card],
            "config":{"name":"v","singleVisual":{"visualType":"card","prototypeQuery":query("prototype")}},
            "query":{"Commands":[{"SemanticQueryDataShapeCommand":{"Query":query("command")}}]}}]}]});
    let projected =
        report_layout(&json!({"name":"synthetic","layout_json":layout.to_string()})).unwrap();
    assert!(!projected.to_string().contains("redact-me"));
    let report = &projected["children"][0]["children"];
    assert_eq!(report.as_array().unwrap().len(), 3);
    let page = &report[0]["children"];
    assert_eq!(page[1]["raw_payload"], json!({"filter":{}}));
    let visual = &page[0]["children"];
    assert_eq!(visual.as_array().unwrap().len(), 2);
    for index in 0..2 {
        assert_eq!(
            visual[index]["raw_payload"],
            report[index + 1]["raw_payload"]
        );
    }
    let payload = &visual[1]["raw_payload"]["filter"];
    assert_eq!(payload["From"][0]["Entity"], "Calendar");
    assert_eq!(
        payload["Where"][0]["Condition"]["Between"]["LowerBound"]["DateSpan"]["Expression"]["DateAdd"]
            ["Amount"],
        -2
    );
}

fn artifact_node_id(payload: &Value, tag: &str) -> Result<String> {
    if let Some(id) = payload["node_ids"].get(tag) {
        let id = string(id)?;
        if let Some(hex) = id.strip_prefix("sn_")
            && hex.len() == 16
            && hex
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Ok(id.to_owned());
        }
        return Err(INVALID);
    }
    node_id(&["pbix", string(&payload["name"])?, tag])
}

fn layout(data: &Value, id: String, meta: &mut Value) -> std::result::Result<Value, &'static str> {
    let mut pages = Vec::new();
    let mut visuals = 0;
    let sections = match data.get("sections") {
        None => &[][..],
        Some(Value::Array(sections)) => sections,
        Some(value @ (Value::Object(_) | Value::String(_))) if !truthy(value) => &[],
        Some(Value::Object(_) | Value::String(_)) => return Err("AttributeError"),
        _ => return Err("TypeError"),
    };
    for (idx, page) in sections.iter().enumerate() {
        if !page.is_object() {
            return Err("AttributeError");
        }
        let index = idx.to_string();
        let fallback = json!(format!("section_{idx}"));
        let name = page
            .get("displayName")
            .filter(|v| truthy(v))
            .or_else(|| page.get("name"))
            .unwrap_or(&fallback)
            .as_str()
            .ok_or("ValueError")?;
        let mut children = Vec::new();
        match page.get("visualContainers") {
            Some(Value::Array(containers)) => {
                for (idx, visual) in containers.iter().enumerate() {
                    if !visual.is_object() {
                        return Err("AttributeError");
                    }
                    let ordinal = idx.to_string();
                    let kind = visual_type(visual);
                    let placeholder = format!("visual_{idx}");
                    let name = if kind.is_empty() { &placeholder } else { &kind };
                    let mut attrs = json!({"visual_type": kind});
                    if let Some(config) = visual["config"].as_str().filter(|c| !c.is_empty()) {
                        attrs["config"] = json!(config);
                    }
                    children.push(node(
                        node_id(&["pbix_section", &index, "visual", &ordinal])
                            .map_err(|_| "ValueError")?,
                        "visual",
                        "visual",
                        name,
                        attrs,
                        visual.clone(),
                        vec![],
                    ));
                }
            }
            None => {}
            Some(value @ (Value::Object(_) | Value::String(_))) if !truthy(value) => {}
            Some(Value::Object(_) | Value::String(_)) => return Err("AttributeError"),
            _ => return Err("TypeError"),
        }
        visuals += children.len();
        pages.push(node(
            node_id(&["pbix_section", &index, name]).map_err(|_| "ValueError")?,
            "page",
            "page",
            name,
            json!({}),
            page.clone(),
            children,
        ));
    }
    meta["pages"] = json!(pages.len());
    meta["visuals"] = json!(visuals);
    Ok(node(
        id,
        "datasource",
        "report_layout",
        "ReportLayout",
        json!({"format": "layout"}),
        if truthy(data) {
            data.clone()
        } else {
            Value::Null
        },
        pages,
    ))
}

pub fn build(payload: &Value) -> Result<Value> {
    let name = string(&payload["name"])?;
    let data_model_present = payload["data_model_member_present"]
        .as_bool()
        .ok_or(INVALID)?;
    let mut meta = payload["layout_meta"].clone();
    let member_present = meta["member_present"].as_bool().ok_or(INVALID)?;
    let mut unsupported = crate::array(&payload["unsupported"])?.to_vec();
    let mut children = Vec::new();
    let data = &payload["sanitized_layout"];
    if !data.is_null() {
        let built = if data.is_object() {
            layout(data, artifact_node_id(payload, "report_layout")?, &mut meta)
        } else {
            Err("ValueError")
        };
        match built {
            Ok(node) => children.push(node),
            Err(class) => unsupported.push(json!({"element": "report_layout", "status": "unsupported", "cause": format!("layout_unreadable: {class}")})),
        }
    }
    if !member_present && !unsupported.iter().any(|v| v["element"] == "report_layout") {
        unsupported.push(json!({"element": "report_layout", "status": "missing", "cause": "report_layout_member_absent"}));
    }
    let status = "unsupported_data_model";
    let cause = "vertipaq_binary_model";
    unsupported.push(json!({
        "element": "data_model", "status": status, "cause": cause, "member_present": data_model_present,
        "detail": "El modo parcial de PBIX conserva el diseño del informe sin leer el modelo binario VertiPaq."
    }));
    children.push(node(
        artifact_node_id(payload, "data_model")?,
        "unknown",
        "data_model",
        "DataModel",
        json!({"status": status, "cause": cause}),
        Value::Null,
        vec![],
    ));
    let root = node(
        node_id(&["pbix", name])?,
        "document",
        "pbix",
        name,
        json!({"format": "pbix", "mode": "partial"}),
        Value::Null,
        children,
    );
    Ok(json!({"root": root, "metadata": {
        "source_name": name, "format": "pbix", "mode": "partial", "layout": meta,
        "unsupported_elements": unsupported,
    }}))
}
