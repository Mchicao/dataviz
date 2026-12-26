use crate::{Failure, INVALID, Result, contracts::python_repr, json_input, string, truthy};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::cell::LazyCell;
use std::collections::{BTreeSet, HashMap, HashSet};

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
            if entry["Expression"].get("Subquery").is_some() {
                continue;
            }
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

fn source_entity<'a>(expression: &'a Value, aliases: &HashMap<&str, &'a str>) -> Option<&'a str> {
    let source = &expression["SourceRef"];
    match (source.get("Source"), source.get("Entity")) {
        (Some(alias), None) => aliases.get(identifier(alias)?).copied(),
        (None, Some(entity)) => identifier(entity),
        _ => None,
    }
}

fn identity<'a>(body: &'a Value, aliases: &HashMap<&str, &'a str>) -> Option<(&'a str, &'a str)> {
    let entity = source_entity(&body["Expression"], aliases)?;
    Some((entity, identifier(&body["Property"])?))
}

fn hierarchy_level(level: &Value, aliases: &HashMap<&str, &str>) -> Option<Value> {
    let hierarchy = &level["Expression"]["Hierarchy"];
    let owner = &hierarchy["Expression"];
    let mut field = json!({"kind":"HierarchyLevel", "property":identifier(&level["Level"])?,
        "aggregation":null, "hierarchy":identifier(&hierarchy["Hierarchy"])?});
    let entity = match owner.get("PropertyVariationSource") {
        Some(variation) => {
            field["variation"] = json!([
                identifier(&variation["Property"])?,
                identifier(&variation["Name"])?
            ]);
            source_entity(&variation["Expression"], aliases)?
        }
        None => source_entity(owner, aliases)?,
    };
    field["entity"] = json!(entity);
    Some(field)
}

fn grand_total_share(body: &Value, aliases: &HashMap<&str, &str>) -> Option<Value> {
    let (part, whole) = (&body["Left"], &body["Right"]["ScopedEval"]);
    if body["Operator"] != 3 || whole["Scope"] != json!([]) || whole["Expression"] != *part {
        return None;
    }
    let mut field = projection(part, aliases)?;
    let shared = field["kind"] == "Measure"
        || (field["kind"] == "Column" && !field["aggregation"].is_null());
    shared.then(|| {
        field["kind"] = json!(SHARE);
        field
    })
}

fn projection(item: &Value, aliases: &HashMap<&str, &str>) -> Option<Value> {
    if let Some(body) = item.get("Arithmetic") {
        return grand_total_share(body, aliases);
    }
    if let Some(level) = item.get("HierarchyLevel") {
        return hierarchy_level(level, aliases);
    }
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
            if let Some(level) = agg["Expression"].get("HierarchyLevel") {
                let mut field = hierarchy_level(level, aliases)?;
                field["aggregation"] = json!(operation);
                return Some(field);
            }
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

fn overlay_source<'a>(query: &'a Value, name: &str) -> Option<Option<&'a Value>> {
    let [transform] = query["Transform"].as_array()?.as_slice() else {
        return None;
    };
    if !matches!(
        transform["Algorithm"].as_str()?,
        "SampleAndDetectAnomaly" | "Forecast"
    ) {
        return None;
    }
    let find = |table: &'a Value, name: &str| {
        let mut found = table["Columns"]
            .as_array()?
            .iter()
            .map(|column| &column["Expression"])
            .filter(|column| column["Name"] == name);
        let column = found.next()?;
        found.next().is_none().then_some(column)
    };
    let (input, output) = (&transform["Input"]["Table"], &transform["Output"]["Table"]);
    if output["Name"] != "output0" || input["Name"] != "input0" {
        return None;
    }
    let column = find(output, name)?;
    if column.get("TransformOutputRoleRef").is_some() {
        return Some(None);
    }
    let body = &column["Column"];
    if body["Expression"]["TransformTableRef"]["Source"] != "input0" {
        return None;
    }
    find(input, body["Property"].as_str()?).map(Some)
}

fn without_overlay(query: &Value, binding: &Value) -> Option<(Value, Value)> {
    query.get("Transform")?;
    let (mut query, mut binding) = (query.clone(), binding.clone());
    let source = query.clone();
    let mut overlay = HashSet::new();
    for (index, item) in query["Select"].as_array_mut()?.iter_mut().enumerate() {
        let body = &item["Column"];
        let Some(table) = body["Expression"].get("TransformTableRef") else {
            continue;
        };
        if table["Source"] != "output0" {
            return None;
        }
        match overlay_source(&source, body["Property"].as_str()?)? {
            Some(expression) => {
                let name = item["Name"].take();
                *item = expression.clone();
                item["Name"] = name;
            }
            None => {
                overlay.insert(index as u64);
            }
        }
    }
    if overlay.is_empty() {
        return None;
    }
    let keep = |list: &mut Value| {
        if let Some(items) = list.as_array_mut() {
            items.retain(|item| !item.as_u64().is_some_and(|index| overlay.contains(&index)));
        }
    };
    if let Some(suppressed) = binding.get_mut("SuppressedJoinPredicates") {
        keep(suppressed);
    }
    for axis in ["Primary", "Secondary"] {
        if let Some(groupings) = binding
            .get_mut(axis)
            .and_then(|axis| axis.get_mut("Groupings"))
            .and_then(Value::as_array_mut)
        {
            for grouping in groupings {
                if let Some(projections) = grouping.get_mut("Projections") {
                    keep(projections);
                }
            }
        }
    }
    Some((query, binding))
}

fn range_slicer(query: &Value, binding: &Value) -> Option<Value> {
    let aliases = sources(query)?;
    let select = query["Select"].as_array()?;
    let fields = select
        .iter()
        .map(|item| projection(item, &aliases))
        .collect::<Option<Vec<_>>>()?;
    let [column, bounds @ ..] = fields.as_slice() else {
        return None;
    };
    let [_] = binding["Primary"]["Groupings"].as_array()?.as_slice() else {
        return None;
    };
    let asked = projection_indexes(binding, select.len())?;
    (binding.get("Secondary").is_none()
        && column["kind"] == "Column"
        && column["aggregation"].is_null()
        && !bounds.is_empty()
        && bounds.iter().all(|bound| {
            matches!(bound["aggregation"].as_str(), Some("min" | "max"))
                && ["kind", "entity", "property"]
                    .iter()
                    .all(|key| bound[*key] == column[*key])
        })
        && asked == (1..select.len()).collect())
    .then(|| {
        let mut binding = binding.clone();
        binding["Primary"]["Groupings"][0]["Projections"] = json!([0]);
        binding
    })
}

const AUTO_DATE_TABLE: &str = "LocalDateTable_";
const SHARE: &str = "Share";

fn auto_date_table(select: &[Value], aliases: &HashMap<&str, &str>) -> Option<String> {
    let mut tables = BTreeSet::new();
    let mut columns = BTreeSet::new();
    for field in select.iter().filter_map(|item| projection(item, aliases)) {
        let entity = field["entity"].as_str()?;
        if let Some(column) = field["variation"][0].as_str() {
            columns.insert((entity.to_owned(), column.to_owned()));
        } else if field["kind"] == "Column"
            && field["aggregation"] == "min"
            && field["property"] == "Date"
            && entity.starts_with(AUTO_DATE_TABLE)
        {
            tables.insert(entity.to_owned());
        }
    }
    (columns.len() == 1 && tables.len() == 1)
        .then(|| tables.pop_first())
        .flatten()
}

#[derive(Default)]
struct Shape {
    fields: Vec<Value>,
    unsupported: bool,
    blank_groups: bool,
    empty_items: bool,
}

fn bindings(single: &Value, query: &Value, binding: Option<&Value>) -> Option<Shape> {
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
    if let Some(table) = auto_date_table(select, &aliases) {
        for field in &mut output {
            if field.get("variation").is_some() {
                field["date_table"] = json!(table);
            }
        }
    }
    let mut shape = Shape {
        fields: output,
        ..Default::default()
    };
    let (Some(binding), Some(indexes)) = (binding, indexes) else {
        return Some(shape);
    };
    let differs = indexes != used;
    let idle = differs && hides_only_measures(select, Some(binding), &aliases, &indexes, &used);
    let hidden = differs && !idle;
    shape.blank_groups =
        !hidden && suppresses_visible_measures(select, binding, &aliases, &used).unwrap_or(false);
    let grouped = if idle {
        !suppresses_only_hidden(binding, &used)
    } else {
        nonempty_shape_member(&binding["SuppressedJoinPredicates"])
    };
    let display = single_table_display(query, binding, &used).unwrap_or(false);
    shape.unsupported = (hidden || grouped) && !shape.blank_groups && !display;
    shape.empty_items = shows_items_without_data(binding) && !shape.unsupported && !display;
    Some(shape)
}

fn suppresses_only_hidden(binding: &Value, used: &HashSet<usize>) -> bool {
    binding["SuppressedJoinPredicates"]
        .as_array()
        .is_none_or(|items| {
            items.iter().all(|item| {
                item.as_u64()
                    .and_then(|index| usize::try_from(index).ok())
                    .is_some_and(|index| !used.contains(&index))
            })
        })
}

fn hides_only_measures(
    select: &[Value],
    binding: Option<&Value>,
    aliases: &HashMap<&str, &str>,
    indexes: &HashSet<usize>,
    used: &HashSet<usize>,
) -> bool {
    let field = |index: &usize| {
        select
            .get(*index)
            .and_then(|item| projection(item, aliases))
    };
    let measure = |index: &usize| field(index).is_some_and(|field| is_measure(&field));
    let suppressed = |index: &usize| {
        binding
            .and_then(|binding| binding["SuppressedJoinPredicates"].as_array())
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.as_u64() == Some(*index as u64))
            })
    };
    used.is_subset(indexes)
        && indexes.difference(used).all(measure)
        && (indexes.iter().all(measure)
            || used
                .iter()
                .any(|index| measure(index) && !suppressed(index))
            || (indexes.difference(used).all(suppressed)
                && !binding.is_some_and(shows_items_without_data)
                && used
                    .iter()
                    .map(|index| {
                        field(index)
                            .filter(|field| field["kind"] == "Column" && !is_measure(field))
                            .and_then(|field| field["entity"].as_str().map(str::to_owned))
                    })
                    .collect::<Option<HashSet<_>>>()
                    .is_some_and(|entities| entities.len() == 1)))
}

fn is_measure(field: &Value) -> bool {
    field["kind"] == "Measure" || field["kind"] == SHARE || !field["aggregation"].is_null()
}

fn suppresses_visible_measures(
    select: &[Value],
    binding: &Value,
    aliases: &HashMap<&str, &str>,
    used: &HashSet<usize>,
) -> Option<bool> {
    let suppressed = binding["SuppressedJoinPredicates"].as_array()?;
    if shows_items_without_data(binding) {
        return None;
    }
    let mut visible = false;
    for index in suppressed {
        let index = usize::try_from(index.as_u64()?).ok()?;
        if !is_measure(&projection(select.get(index)?, aliases)?) {
            return None;
        }
        visible |= used.contains(&index);
    }
    Some(visible)
}

fn single_table_display(query: &Value, binding: &Value, used: &HashSet<usize>) -> Option<bool> {
    let [source] = query["From"].as_array()?.as_slice() else {
        return None;
    };
    let [group] = binding["Primary"]["Groupings"].as_array()?.as_slice() else {
        return None;
    };
    if binding.get("Secondary").is_some()
        || query.get("Where").is_some()
        || query.get("OrderBy").is_some()
    {
        return None;
    }
    let aliases = sources(query)?;
    let mut columns = 0;
    let mut hidden = HashSet::new();
    for (index, item) in query["Select"].as_array()?.iter().enumerate() {
        let field = projection(item, &aliases)?;
        if field["entity"] != source["Entity"]
            || !field["aggregation"].is_null()
            || field["kind"] == "HierarchyLevel"
        {
            return None;
        }
        if field["kind"] == "Column" {
            if !used.contains(&index) {
                return None;
            }
            columns += 1;
        } else if !used.contains(&index) {
            hidden.insert(index);
        }
    }
    let indexes = |list: &Value| -> Option<HashSet<usize>> {
        list.as_array()?
            .iter()
            .map(|v| usize::try_from(v.as_u64()?).ok())
            .collect()
    };
    Some(
        columns == 1
            && !hidden.is_empty()
            && indexes(&group["ShowItemsWithNoData"])? == *used
            && indexes(&binding["SuppressedJoinPredicates"])? == hidden
            && indexes(&group["Projections"])? == used.union(&hidden).copied().collect(),
    )
}

fn nonempty_shape_member(value: &Value) -> bool {
    !value.is_null() && !value.as_array().is_some_and(Vec::is_empty)
}

fn unsupported_grouping(binding: &Value) -> bool {
    nonempty_shape_member(&binding["SuppressedJoinPredicates"]) || shows_items_without_data(binding)
}

fn shows_items_without_data(binding: &Value) -> bool {
    ["Primary", "Secondary"]
        .into_iter()
        .filter_map(|axis| binding[axis]["Groupings"].as_array())
        .flatten()
        .any(|grouping| nonempty_shape_member(&grouping["ShowItemsWithNoData"]))
}

fn same_projection(left: &Value, right: &Value) -> bool {
    [
        "kind",
        "entity",
        "property",
        "aggregation",
        "hierarchy",
        "variation",
    ]
    .iter()
    .all(|key| left[*key] == right[*key])
}

fn selects(query: &Value, field: &Value, aliases: &HashMap<&str, &str>) -> bool {
    query["Select"].as_array().is_none_or(|items| {
        items.iter().any(|item| {
            projection(item, aliases).is_none_or(|selected| same_projection(&selected, field))
        })
    })
}

fn order_by(query: &Value, bindings: &[Value], kind: &str) -> Option<Vec<Value>> {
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
        let position = bindings
            .iter()
            .position(|binding| same_projection(binding, &field));
        let Some(index) = position else {
            if selects(query, &field, &aliases) {
                return None;
            }
            if kind == "kpi" && field["kind"] == "Measure" {
                keys.push(json!({"measure": field["property"], "direction": direction}));
            }
            continue;
        };
        if !seen.insert(index) {
            continue;
        }
        keys.push(json!({"index": index, "direction": direction}));
    }
    Some(keys)
}

const STYLE_LITERALS: [(&str, &str, &str); 11] = [
    ("slicer", "data", "mode"),
    ("slicer", "selection", "singleSelect"),
    ("slicer", "selection", "strictSingleSelect"),
    ("slicer", "general", "orientation"),
    ("scatterChart", "categoryLabels", "show"),
    ("lineStackedColumnComboChart", "valueAxis", "secShow"),
    ("lineStackedColumnComboChart", "valueAxis", "secStart"),
    ("lineStackedColumnComboChart", "valueAxis", "secEnd"),
    ("lineClusteredColumnComboChart", "valueAxis", "secShow"),
    ("lineClusteredColumnComboChart", "valueAxis", "secStart"),
    ("lineClusteredColumnComboChart", "valueAxis", "secEnd"),
];

fn level_order(bindings: &[Value]) -> Vec<Value> {
    bindings
        .iter()
        .enumerate()
        .filter(|(_, field)| {
            field["kind"] == "HierarchyLevel"
                && field["role"] == "Category"
                && field["aggregation"].is_null()
        })
        .map(|(index, _)| json!({"index": index, "direction": "asc"}))
        .collect()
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

#[derive(Clone, Copy, PartialEq)]
struct Target<'a> {
    kind: &'static str,
    function: Option<u64>,
    entity: &'a str,
    property: &'a str,
}

impl Target<'_> {
    fn expression(&self, source: &Value) -> Value {
        let field =
            json!({(self.kind):{"Expression":{"SourceRef":source},"Property":self.property}});
        match self.function {
            Some(function) => json!({"Aggregation":{"Expression":field,"Function":function}}),
            None => field,
        }
    }
}

fn filter_target<'a>(target: &'a Value, aliases: &HashMap<&str, &'a str>) -> Option<Target<'a>> {
    if target.as_object()?.len() != 1 {
        return None;
    }
    if let Some(aggregation) = target.get("Aggregation") {
        let inner = filter_target(&aggregation["Expression"], aliases)?;
        let function = aggregation["Function"].as_u64().filter(|n| *n <= 5)?;
        return (aggregation.as_object()?.len() == 2
            && inner.kind == "Column"
            && inner.function.is_none())
        .then_some(Target {
            function: Some(function),
            ..inner
        });
    }
    let kind = ["Column", "Measure"]
        .into_iter()
        .find(|kind| target.get(*kind).is_some())?;
    let body = &target[kind];
    let (entity, property) = identity(body, aliases)?;
    (body.as_object()?.len() == 2
        && body["Expression"].as_object()?.len() == 1
        && body["Expression"]["SourceRef"].as_object()?.len() == 1
        && property.trim() == property)
        .then_some(Target {
            kind,
            function: None,
            entity,
            property,
        })
}

fn filter_column<'a>(
    target: &'a Value,
    aliases: &HashMap<&str, &'a str>,
) -> Option<(&'a str, &'a str)> {
    filter_target(target, aliases)
        .filter(|target| target.kind == "Column" && target.function.is_none())
        .map(|target| (target.entity, target.property))
}

fn datetime_literal(token: &str) -> bool {
    token
        .strip_prefix("datetime'")
        .and_then(|rest| rest.strip_suffix('\''))
        .is_some_and(|text| {
            (19..=27).contains(&text.len())
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || b"-:T.".contains(&byte))
        })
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
                || datetime_literal(token)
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
    let expression = filter_operand(&body["Expression"], depth + 1)?;
    let literal = expression.get("Literal").is_some();
    let unit = body["TimeUnit"]
        .as_u64()
        .filter(|unit| *unit <= 3 || (*unit == 5 && literal && kind == "DateSpan"))?;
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
    card: Option<Target<'_>>,
) -> Option<Value> {
    let (target, clean) = clean_condition(condition, aliases, card, 0)?;
    let entity = target.entity;
    let mut result = json!({
        "field":target.expression(&json!({"Entity":entity})),
        "filter":{"From":[{"Name":"f","Entity":entity,"Type":0}],"Where":[{"Condition":clean}]}});
    if target.kind == "Measure" || target.function.is_some() {
        result["type"] = json!("Advanced");
    }
    Some(result)
}

fn clean_condition<'a>(
    condition: &'a Value,
    aliases: &HashMap<&str, &'a str>,
    card: Option<Target<'a>>,
    depth: u8,
) -> Option<(Target<'a>, Value)> {
    if let Some(either) = condition.get("Or") {
        if depth > 8 || condition.as_object()?.len() != 1 || either.as_object()?.len() != 2 {
            return None;
        }
        let (target, left) = clean_condition(&either["Left"], aliases, card, depth + 1)?;
        let (_, right) = clean_condition(&either["Right"], aliases, Some(target), depth + 1)?;
        return Some((target, json!({"Or":{"Left":left,"Right":right}})));
    }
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
                && matches!(body["ComparisonKind"].as_u64()?, 0..=4)
                && (!negated || body["ComparisonKind"] == 0) =>
        {
            &body["Left"]
        }
        "Contains" | "StartsWith" if body.as_object()?.len() == 2 => &body["Left"],
        _ => return None,
    };
    let target = filter_target(target, aliases)?;
    if card.is_some_and(|field| field != target) {
        return None;
    }
    let column = target.expression(&json!({"Source":"f"}));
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
            if body["Right"].get("Literal").is_none()
                && (kind != "Comparison"
                    || body["Right"]["DateSpan"]["Expression"]
                        .get("Literal")
                        .is_none())
            {
                return None;
            }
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
    Some((target, clean))
}

fn ranking_filter(
    condition: &Value,
    query: &Value,
    aliases: &HashMap<&str, &str>,
    card: Option<Target<'_>>,
) -> Option<Value> {
    let body = &condition["In"];
    let [column] = body["Expressions"].as_array()?.as_slice() else {
        return None;
    };
    let target = filter_target(column, aliases)?;
    if body.as_object()?.len() != 2
        || target.kind != "Column"
        || target.function.is_some()
        || card.is_some_and(|field| field != target)
    {
        return None;
    }
    let name = identifier(&body["Table"]["SourceRef"]["Source"])?;
    let mut subqueries = query["From"]
        .as_array()?
        .iter()
        .filter(|entry| entry["Name"] == name);
    let inner = &subqueries.next()?["Expression"]["Subquery"]["Query"];
    if subqueries.next().is_some() || inner.get("Where").is_some() || inner.get("Skip").is_some() {
        return None;
    }
    let sources = sources(inner)?;
    let ([select], [order]) = (
        inner["Select"].as_array()?.as_slice(),
        inner["OrderBy"].as_array()?.as_slice(),
    ) else {
        return None;
    };
    if filter_column(&json!({"Column":select["Column"]}), &sources)?
        != (target.entity, target.property)
    {
        return None;
    }
    let measure = filter_target(&order["Expression"], &sources).filter(|measure| {
        measure.kind == "Measure" || matches!(measure.function, Some(0 | 1 | 2 | 5))
    })?;
    let count = inner["Top"].as_u64()?;
    let mut from = vec![json!({"Name":"f","Entity":target.entity,"Type":0})];
    let mut owner = "f";
    if measure.entity != target.entity {
        from.push(json!({"Name":"m","Entity":measure.entity,"Type":0}));
        owner = "m";
    }
    let column = target.expression(&json!({"Source":"f"}));
    Some(
        json!({"type":"TopN","field":target.expression(&json!({"Entity":target.entity})),
        "filter":{"Version":2,"From":[
            {"Name":"r","Type":2,"Expression":{"Subquery":{"Query":{"Version":2,"From":from,
                "Select":[{"Column":column["Column"],"Name":"field"}],
                "OrderBy":[{"Direction":order["Direction"],"Expression":measure.expression(&json!({"Source":owner}))}],
                "Top":count}}}},
            {"Name":"f","Entity":target.entity,"Type":0}],
        "Where":[{"Condition":{"In":{"Expressions":[column],"Table":{"SourceRef":{"Source":"r"}}}}}]}}),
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

fn names_auto_date_level(field: &Value, aliases: &HashMap<&str, &str>) -> bool {
    field["HierarchyLevel"]["Expression"]["Hierarchy"]["Expression"]["PropertyVariationSource"]
        .is_object()
        && !aliases.is_empty()
        && aliases
            .values()
            .all(|entity| entity.starts_with("LocalDateTable_"))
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
            if names_auto_date_level(field, &aliases) {
                continue;
            }
            let target = filter_target(field, &aliases)?;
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
        let column = match card {
            Some(target) if target.kind != "Column" || target.function.is_some() => return None,
            card => card.map(|target| (target.entity, target.property)),
        };
        return Some(vec![projected_descriptor(query, column)?]);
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
            } else if condition["In"].get("Table").is_some() {
                result.push(ranking_filter(condition, query, &aliases, card)?);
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
    selections: &[&Value],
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
    let recorded = !raw.is_null();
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
    for query in queries.iter().filter(|_| !recorded) {
        if query
            .get("Where")
            .is_some_and(|value| value.as_array().is_none_or(|rows| !rows.is_empty()))
        {
            append(query, None);
        }
    }
    for selection in selections {
        for mut filter in
            projected_filters(selection, None).unwrap_or_else(|| vec![json!({"filter":{}})])
        {
            filter["selection"] = json!(true);
            filters.push(filter);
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
        let field = matches.next()?;
        let name = field["property"].as_str()?;
        let shown = if field["kind"] == SHARE {
            format!("%GT {name}")
        } else {
            name.to_owned()
        };
        matches.next().is_none().then_some(shown)
    };
    let value = property("Y")?;
    let category = property("Category")?;
    if fields.iter().any(|field| field["role"] == "Y2") {
        return Some(format!("{value} / {} · {category}", property("Y2")?));
    }
    Some(format!("{value} · {category}"))
}

fn visual_title(single: &Value, kind: &str) -> Option<String> {
    if matches!(kind, "textbox" | "aiNarratives")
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
const OTHER_PAGE: &str = "bookmark changes a page that it does not open";

const NAVIGATOR_BUTTONS: usize = 100;

struct Section {
    kind: i64,
    drillthrough: Option<Vec<Value>>,
}

struct Report<'a> {
    sections: HashMap<String, Section>,
    pages: &'a [Value],
    bookmarks: &'a Value,
}

type Checked<T> = std::result::Result<T, &'static str>;

#[derive(Default)]
struct BookmarkEffect {
    target: Option<String>,
    shown: BTreeSet<String>,
    hidden: BTreeSet<String>,
}

impl BookmarkEffect {
    fn set(&mut self, name: &str, hidden: bool) {
        if hidden {
            self.hidden.insert(name.to_owned());
        } else {
            self.shown.insert(name.to_owned());
        }
    }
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

fn bookmark_targets(options: &Value) -> Checked<Option<HashSet<&str>>> {
    if options["applyOnlyToTargetVisuals"] != true {
        return Ok(None);
    }
    options["targetVisualNames"]
        .as_array()
        .ok_or(UNSUPPORTED_STATE)?
        .iter()
        .map(|name| name.as_str().ok_or(UNSUPPORTED_STATE))
        .collect::<Checked<_>>()
        .map(Some)
}

fn authored_visuals(report: &Report, page_id: &str) -> HashMap<String, Value> {
    let page = report.pages.iter().enumerate().find(|(index, page)| {
        label(&page["name"], &format!("section_{index}")).is_ok_and(|id| id == page_id)
    });
    page.and_then(|(_, page)| page["visualContainers"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|visual| {
            let mut config = embedded(&visual["config"])?.into_owned();
            let name = config["name"].as_str()?.to_owned();
            Some((name, config.get_mut("singleVisual")?.take()))
        })
        .collect()
}

fn changed_objects(objects: &Value, authored: &Value, data: bool, display: bool) -> Checked<()> {
    for (operation, cards) in objects.as_object().ok_or(UNSUPPORTED_STATE)? {
        if operation != "merge" {
            if display {
                return Err(DISPLAY_STATE);
            }
            continue;
        }
        for (card, entries) in cards.as_object().ok_or(UNSUPPORTED_STATE)? {
            for entry in entries.as_array().ok_or(UNSUPPORTED_STATE)? {
                for (name, value) in entry["properties"].as_object().ok_or(UNSUPPORTED_STATE)? {
                    if card == "general" && name == "filter" {
                        if data {
                            return Err(DATA_STATE);
                        }
                        continue;
                    }
                    let unchanged = authored["objects"][card].as_array().is_some_and(|items| {
                        items.iter().any(|item| {
                            item.get("selector") == entry.get("selector")
                                && item["properties"].get(name) == Some(value)
                        })
                    });
                    if display && !unchanged {
                        return Err(DISPLAY_STATE);
                    }
                }
            }
        }
    }
    Ok(())
}

fn visual_state<'a>(
    visual: &Value,
    authored: impl Fn() -> &'a Value,
    data: bool,
    display: bool,
) -> Checked<bool> {
    let mut hidden = false;
    for (key, value) in visual.as_object().ok_or(UNSUPPORTED_STATE)? {
        match key.as_str() {
            "filters" if data && !neutral_filters(value) => return Err(DATA_STATE),
            "filters" => {}
            "singleVisual" => {
                for (name, item) in value.as_object().ok_or(UNSUPPORTED_STATE)? {
                    match name.as_str() {
                        "visualType" => {}
                        "objects" if empty_object(item) || !(data || display) => {}
                        "objects" => changed_objects(item, authored(), data, display)?,
                        "display" if display => match item["mode"].as_str() {
                            Some("hidden") => hidden = true,
                            _ => return Err(DISPLAY_STATE),
                        },
                        "display" => {}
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
    Ok(hidden)
}

fn group_state(
    groups: &Value,
    targets: Option<&HashSet<&str>>,
    depth: usize,
    effect: &mut BookmarkEffect,
) -> Checked<()> {
    if depth > 64 {
        return Err(UNSUPPORTED_STATE);
    }
    for (name, group) in groups.as_object().ok_or(UNSUPPORTED_STATE)? {
        let state = group.as_object().ok_or(UNSUPPORTED_STATE)?;
        if state
            .keys()
            .any(|key| !matches!(key.as_str(), "isHidden" | "children"))
        {
            return Err(DISPLAY_STATE);
        }
        if targets.is_none_or(|targets| targets.contains(name.as_str())) {
            effect.set(name, group["isHidden"] == true);
        }
        if let Some(children) = state.get("children") {
            group_state(children, targets, depth + 1, effect)?;
        }
    }
    Ok(())
}

fn bookmark_effect(bookmark: &Value, report: &Report, page_id: &str) -> Checked<BookmarkEffect> {
    if bookmark.get("children").is_some() {
        return Err(UNSUPPORTED_STATE);
    }
    let state = bookmark["explorationState"]
        .as_object()
        .ok_or(UNSUPPORTED_STATE)?;
    let options = &bookmark["options"];
    let data = options["suppressData"] != true;
    let display = options["suppressDisplay"] != true;
    let stays = options["suppressActiveSection"] == true;
    let targets = bookmark_targets(options)?;
    let mut effect = BookmarkEffect::default();
    let mut changed_pages: BTreeSet<&str> = BTreeSet::new();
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
                    if !report.sections.contains_key(name) {
                        return Err(MISSING_PAGE);
                    }
                    let authored = LazyCell::new(|| authored_visuals(report, name));
                    let before = effect.shown.len() + effect.hidden.len();
                    for (part, item) in entry.as_object().ok_or(UNSUPPORTED_STATE)? {
                        match part.as_str() {
                            "visualContainers" => {
                                for (id, visual) in item.as_object().ok_or(UNSUPPORTED_STATE)? {
                                    if targets
                                        .as_ref()
                                        .is_some_and(|targets| !targets.contains(id.as_str()))
                                    {
                                        continue;
                                    }
                                    let hidden = visual_state(
                                        visual,
                                        || authored.get(id).unwrap_or(&Value::Null),
                                        data,
                                        display,
                                    )?;
                                    if display {
                                        effect.set(id, hidden);
                                    }
                                }
                            }
                            "filters" if data && !neutral_filters(item) => return Err(DATA_STATE),
                            "filters" => {}
                            "visualContainerGroups" if display => {
                                group_state(item, targets.as_ref(), 0, &mut effect)?;
                            }
                            "visualContainerGroups" => {}
                            _ => return Err(UNSUPPORTED_STATE),
                        }
                    }
                    if effect.shown.len() + effect.hidden.len() > before {
                        changed_pages.insert(name);
                    }
                }
            }
            _ => return Err(UNSUPPORTED_STATE),
        }
    }
    if !stays {
        let target = state
            .get("activeSection")
            .and_then(Value::as_str)
            .ok_or(MISSING_PAGE)?;
        match report.sections.get(target) {
            Some(section) if section.kind != TOOLTIP_PAGE => {
                effect.target = Some(target.to_owned());
            }
            _ => return Err(MISSING_PAGE),
        }
    }
    let opened = effect.target.as_deref().unwrap_or(page_id);
    if changed_pages.iter().any(|page| *page != opened) {
        return Err(OTHER_PAGE);
    }
    Ok(effect)
}

fn bookmark_action(bookmark: Option<&Value>, report: &Report, page_id: &str) -> Value {
    let refused = |reason: &str| json!({"kind": "bookmark", "target_page": null, "fields": [], "reason": reason});
    let Some(bookmark) = bookmark else {
        return refused("bookmark is missing");
    };
    match bookmark_effect(bookmark, report, page_id) {
        Err(reason) => refused(reason),
        Ok(effect) => {
            let mut found = json!({
                "kind": "bookmark", "target_page": effect.target, "fields": [], "reason": null
            });
            if !effect.shown.is_empty() || !effect.hidden.is_empty() {
                found["visibility"] = json!({"shown": effect.shown, "hidden": effect.hidden});
            }
            found
        }
    }
}

fn bookmark_leaves<'a>(items: &'a Value, depth: usize, found: &mut Vec<&'a Value>) {
    for item in items.as_array().into_iter().flatten() {
        if !item["children"].is_array() {
            found.push(item);
        } else if depth < 8 {
            bookmark_leaves(&item["children"], depth + 1, found);
        }
    }
}

fn navigator_actions(visual: &Value, report: &Report, page_id: &str) -> Vec<Value> {
    let group = literal_text(&visual["objects"]["bookmarks"][0]["properties"]["bookmarkGroup"])
        .filter(|name| !name.is_empty());
    let mut leaves = Vec::new();
    match group {
        None => bookmark_leaves(report.bookmarks, 0, &mut leaves),
        Some(name) => {
            if let Some(found) = find_bookmark(report.bookmarks, &name, 0) {
                bookmark_leaves(&found["children"], 0, &mut leaves);
            }
        }
    }
    leaves
        .into_iter()
        .take(NAVIGATOR_BUTTONS)
        .filter_map(|bookmark| {
            let label = ["displayName", "name"]
                .iter()
                .filter_map(|key| bookmark[key].as_str())
                .find(|text| !text.trim().is_empty())?;
            let mut action = bookmark_action(Some(bookmark), report, page_id);
            action["label"] = json!(label);
            Some(action)
        })
        .collect()
}

pub fn pbir_navigator(
    visual: &Value,
    bookmarks: &Value,
    pages: &[(String, bool)],
    page_id: &str,
) -> Vec<Value> {
    let sections = pages
        .iter()
        .map(|(id, tooltip)| {
            let section = Section {
                kind: if *tooltip { TOOLTIP_PAGE } else { 0 },
                drillthrough: None,
            };
            (id.clone(), section)
        })
        .collect();
    let report = Report {
        sections,
        pages: &[],
        bookmarks,
    };
    navigator_actions(visual, &report, page_id)
}

fn visual_action(single: &Value, report: &Report, page_id: &str) -> Option<Value> {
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
        "Bookmark" => {
            let name = destination("bookmark");
            let bookmark = name.and_then(|name| find_bookmark(report.bookmarks, &name, 0));
            Some(bookmark_action(bookmark, report, page_id))
        }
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

pub(crate) fn saved_selections<'a>(single: &'a Value, kind: &str) -> Vec<&'a Value> {
    if !matches!(kind, "slicer" | "advancedSlicerVisual") {
        return Vec::new();
    }
    single["objects"]["general"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| &entry["properties"]["filter"]["filter"])
        .filter(|query| {
            query["Where"]
                .as_array()
                .is_some_and(|clauses| !clauses.is_empty())
        })
        .collect()
}

fn page_interactions(page: &Value) -> Value {
    let Some(config) = embedded(&page["config"]) else {
        return Value::Null;
    };
    let rules: Vec<Value> = config["relationships"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|rule| {
            let kind = match rule["type"].as_u64()? {
                1 => "DataFilter",
                2 => "HighlightFilter",
                3 => "NoFilter",
                _ => return None,
            };
            Some(json!({"source": rule["source"], "target": rule["target"], "type": kind}))
        })
        .collect();
    if rules.is_empty() {
        return Value::Null;
    }
    json!({ "visualInteractions": rules })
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
    if matches!(kind, "shape" | "basicShape") && single["objects"].is_object() {
        position["visual"] = json!({"objects":single["objects"]});
    }
    let style: Map<String, Value> = STYLE_LITERALS
        .iter()
        .filter(|(native, _, _)| {
            kind == *native || (*native == "slicer" && kind.starts_with("ChicletSlicer"))
        })
        .filter_map(|(_, object, property)| {
            let value =
                &single["objects"][object][0]["properties"][property]["expr"]["Literal"]["Value"];
            let text = value.as_str().filter(|text| text.len() <= 64)?;
            Some((format!("{object}.{property}"), json!(text)))
        })
        .collect();
    if !style.is_empty() {
        position["pbix_style"] = Value::Object(style);
    }
    if kind.to_ascii_lowercase().starts_with("deneb")
        || kind.to_ascii_lowercase().starts_with("betadeneb")
    {
        let props = &single["objects"]["vega"][0]["properties"];
        if let Some(spec) = literal(&props["jsonSpec"]).filter(|s| s.len() <= 65536) {
            position["deneb_spec"] = json!(spec);
        }
    }
    let parent = label(&config["parentGroupName"], "")?;
    if !parent.is_empty() {
        position["parentGroupName"] = json!(parent);
    }
    if kind == "image" {
        let general = &single["objects"]["general"][0]["properties"];
        let image = &single["objects"]["image"][0]["properties"];
        let container = &single["vcObjects"];
        position["pbix_image"] = json!({
            "objects": {
                "general": [{"properties": {
                    "imageUrl": general["imageUrl"], "imageScaling": general["imageScaling"],
                    "scaling": general["scaling"]
                }}],
                "image": [{"properties": {
                    "sourceFile": image["sourceFile"], "imageUrl": image["imageUrl"],
                    "imageScaling": image["imageScaling"], "scaling": image["scaling"], "fit": image["fit"]
                }}]
            },
            "vcObjects": {
                "general": [{"properties":{"altText":container["general"][0]["properties"]["altText"]}}],
                "visualLink": container["visualLink"]
            }
        });
    }
    if single["display"]["mode"] == "hidden" || config["singleVisualGroup"]["isHidden"] == true {
        position["pbix_hidden"] = Value::Bool(true);
    }
    if let Some(action) = visual_action(single, report, page_id) {
        position["pbix_action"] = action;
    }
    if kind == "bookmarkNavigator" {
        position["pbix_navigator"] = json!(navigator_actions(single, report, page_id));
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
    let resolved = without_overlay(&shape["Query"], &shape["Binding"]);
    let overlay = resolved.is_some();
    let (command, grouping) = resolved.as_ref().map_or_else(
        || (&shape["Query"], shape.get("Binding")),
        |(query, binding)| (query, Some(binding).filter(|binding| !binding.is_null())),
    );
    let prototype = &single["prototypeQuery"];
    if single.get("projections").is_some() {
        let query = if command.is_null() {
            prototype
        } else {
            command
        };
        let range = grouping
            .filter(|_| kind == "slicer")
            .and_then(|grouping| range_slicer(query, grouping));
        let Shape {
            fields,
            unsupported,
            blank_groups,
            empty_items,
        } = bindings(single, query, range.as_ref().or(grouping)).unwrap_or_default();
        if unsupported || (fields.is_empty() && unsupported_grouping(&shape["Binding"])) {
            position["pbix_query_shape_unsupported"] = Value::Bool(true);
        }
        for (key, set) in [
            ("pbix_blank_groups_omitted", blank_groups),
            ("pbix_empty_items_omitted", empty_items),
            ("pbix_overlay_omitted", overlay && !fields.is_empty()),
        ] {
            if set {
                position[key] = Value::Bool(true);
            }
        }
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
            let keys = order_by(sort, &fields, kind);
            if keys.as_ref().is_none_or(|keys| !keys.is_empty()) {
                position["pbix_order_by"] = keys.map_or(Value::Null, Value::Array);
            }
        } else {
            let keys = level_order(&fields);
            if !keys.is_empty() {
                position["pbix_order_by"] = Value::Array(keys);
            }
        }
        position["pbix_bindings"] = Value::Array(fields);
        if let Some(reduction) = shape.get("Binding").and_then(data_reduction) {
            position["pbix_data_reduction"] = reduction;
        }
    }
    let visual_id = node_id(&["pbix_section", page_id, "visual", id])?;
    let mut filters = Vec::new();
    append_filters(
        visual,
        &visual_id,
        &[prototype, command],
        &saved_selections(single, kind),
        &mut filters,
    )?;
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
    if sections.is_empty() {
        return Err(INVALID);
    }
    let config = embedded(&data["config"]).unwrap_or(std::borrow::Cow::Owned(Value::Null));
    let mut context = Report {
        sections: HashMap::new(),
        pages: sections,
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
        append_filters(page, &page_id, &[], &[], &mut visuals)?;
        pages.push(node(
            page_id,
            "page",
            "page",
            label(&page["displayName"], id)?,
            attrs,
            page_interactions(page),
            visuals,
        ));
    }
    let report_id = node_id(&["pbix", "report_layout"])?;
    append_filters(&data, &report_id, &[], &[], &mut pages)?;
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
fn display_only_hidden_measure_requires_exact_group_membership() {
    let query = json!({"From":[{"Name":"s","Entity":"Sales","Type":0}],
        "Select":[{"Name":"Month","Column":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Month"}},
                  {"Name":"Color","Measure":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Color"}}]});
    let mut binding = json!({"Primary":{"Groupings":[{"Projections":[0,1],"ShowItemsWithNoData":[0]}]},
        "SuppressedJoinPredicates":[1]});
    let single = json!({"projections":{"Values":[{"queryRef":"Month"}]}});
    let shape = bindings(&single, &query, Some(&binding)).unwrap();
    assert!(!shape.unsupported && !shape.empty_items);
    binding["SuppressedJoinPredicates"] = json!([0]);
    assert!(
        bindings(&single, &query, Some(&binding))
            .unwrap()
            .unsupported
    );
}

#[test]
fn visible_suppressed_measures_stay_executable_and_flag_blank_groups() {
    let query = json!({"From":[{"Name":"a","Entity":"Accounts","Type":0},{"Name":"s","Entity":"Sales","Type":0}],
        "Select":[{"Name":"State","Column":{"Expression":{"SourceRef":{"Source":"a"}},"Property":"State"}},
                  {"Name":"Revenue","Measure":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Revenue"}}]});
    let single = json!({"projections":{"Category":[{"queryRef":"State"}],"Tooltips":[{"queryRef":"Revenue"}]}});
    let shape = |suppressed: Value, shown: Value| {
        let binding = json!({"Primary":{"Groupings":[{"Projections":[0,1],"ShowItemsWithNoData":shown}]},
            "SuppressedJoinPredicates":suppressed});
        let shape = bindings(&single, &query, Some(&binding)).unwrap();
        (shape.fields.len(), shape.unsupported, shape.blank_groups)
    };
    assert_eq!(shape(json!([1]), Value::Null), (2, false, true));
    assert_eq!(shape(json!([]), Value::Null), (2, false, false));
    for (suppressed, shown) in [
        (json!([0]), Value::Null),
        (json!([0, 1]), Value::Null),
        (json!([2]), Value::Null),
        (json!(["1"]), Value::Null),
        (json!([1]), json!([0])),
    ] {
        assert_eq!(shape(suppressed, shown), (2, true, false));
    }
}

#[test]
fn hidden_measures_do_not_change_the_groups_that_visible_ones_define() {
    let query = json!({"From":[{"Name":"s","Entity":"Sales","Type":0}],
        "Select":[{"Name":"Region","Column":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Region"}},
                  {"Name":"Revenue","Measure":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Revenue"}},
                  {"Name":"Color","Measure":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Color"}}]});
    let single =
        json!({"projections":{"Rows":[{"queryRef":"Region"}],"Values":[{"queryRef":"Revenue"}]}});
    let shape = |suppressed: Value, shown: Value| {
        let binding = json!({"Primary":{"Groupings":[{"Projections":[0,1,2],"ShowItemsWithNoData":shown}]},
            "SuppressedJoinPredicates":suppressed});
        let shape = bindings(&single, &query, Some(&binding)).unwrap();
        (shape.unsupported, shape.empty_items)
    };
    assert_eq!(shape(json!([2]), Value::Null), (false, false));
    assert_eq!(shape(Value::Null, Value::Null), (false, false));
    assert_eq!(shape(json!([1, 2]), Value::Null), (true, false));
    assert_eq!(shape(json!([2]), json!([0])), (false, true));
    assert_eq!(shape(json!([1]), json!([0])), (true, false));
}

#[test]
fn suppressed_measures_never_filter_the_columns_of_one_table() {
    let field = |kind: &str, alias: &str, name: &str| json!({"Name":name,(kind):{"Expression":{"SourceRef":{"Source":alias}},"Property":name}});
    let shape = |second: &str, suppressed: Value| {
        let query = json!({"From":[{"Name":"c","Entity":"Customers"},{"Name":"t","Entity":"Territories"}],
            "Select":[field("Column","c","Name"),field("Column",second,"City"),field("Measure","c","Tip")]});
        let single = json!({"projections":{"Values":[{"queryRef":"Name"},{"queryRef":"City"}]}});
        let binding = json!({"Primary":{"Groupings":[{"Projections":[0,1,2]}]},"SuppressedJoinPredicates":suppressed});
        bindings(&single, &query, Some(&binding))
            .unwrap()
            .unsupported
    };
    assert!(!shape("c", json!([2])));
    assert!(shape("t", json!([2])));
    assert!(shape("c", json!([])));
}

#[test]
fn hidden_and_visible_suppressed_measures_need_another_visible_measure() {
    let measure = |name: &str| json!({"Name":name,"Measure":{"Expression":{"SourceRef":{"Source":"s"}},"Property":name}});
    let query = json!({"From":[{"Name":"s","Entity":"Sales"}],
        "Select":[{"Name":"Region","Column":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Region"}},
                  measure("X"),measure("Tip"),measure("Color")]});
    let single = json!({"projections":{"Category":[{"queryRef":"Region"}],"X":[{"queryRef":"X"}],"Tooltips":[{"queryRef":"Tip"}]}});
    let shape = |suppressed: Value| {
        let binding = json!({"Primary":{"Groupings":[{"Projections":[0,1,2,3]}]},"SuppressedJoinPredicates":suppressed});
        let shape = bindings(&single, &query, Some(&binding)).unwrap();
        (shape.unsupported, shape.blank_groups)
    };
    assert_eq!(shape(json!([2, 3])), (false, true));
    assert_eq!(shape(json!([1, 2, 3])), (true, false));
}

#[test]
fn a_share_of_the_grand_total_keeps_the_value_it_divides() {
    let source = json!({"SourceRef":{"Source":"s"}});
    let sales = json!({"Measure":{"Expression":source,"Property":"Sales"}});
    let units = json!({"Aggregation":{"Function":0,"Expression":{"Column":{"Expression":source,"Property":"Units"}}}});
    let field = |part: &Value, whole: &Value, scope: Value, operator: u64| {
        projection(
            &json!({"Name":"x","Arithmetic":{"Left":part,"Operator":operator,
                "Right":{"ScopedEval":{"Expression":whole,"Scope":scope}}}}),
            &HashMap::from([("s", "Fact")]),
        )
    };
    assert_eq!(
        field(&sales, &sales, json!([]), 3).unwrap(),
        json!({"kind":"Share","entity":"Fact","property":"Sales","aggregation":null})
    );
    assert_eq!(
        field(&units, &units, json!([]), 3).unwrap(),
        json!({"kind":"Share","entity":"Fact","property":"Units","aggregation":"sum"})
    );
    let column = &units["Aggregation"]["Expression"];
    assert!(field(&sales, &units, json!([]), 3).is_none());
    assert!(field(&sales, &sales, json!([column]), 3).is_none());
    assert!(field(&sales, &sales, json!([]), 2).is_none());
    assert!(field(column, column, json!([]), 3).is_none());
}

#[cfg(test)]
fn level(alias: &str, level: &str, variation: bool) -> Value {
    let source = json!({"SourceRef":{"Source":alias}});
    let owner = if variation {
        json!({"PropertyVariationSource":{"Expression":source,"Name":"Variation","Property":"Day"}})
    } else {
        source
    };
    json!({"Name":level,"HierarchyLevel":{"Expression":{"Hierarchy":{"Expression":owner,"Hierarchy":"Dates"}},"Level":level}})
}

#[test]
fn auto_date_levels_name_the_date_table_that_the_query_reads() {
    let least = |alias: &str, name: &str| json!({"Name":name,"Aggregation":{"Function":3,"Expression":{"Column":{"Expression":{"SourceRef":{"Source":alias}},"Property":"Date"}}}});
    let single =
        json!({"projections":{"Category":[{"queryRef":"Year"}],"Y":[{"queryRef":"Total"}]}});
    let table = |extra: Vec<Value>| {
        let mut query = json!({"From":[{"Name":"s","Entity":"Sales"},
                {"Name":"a","Entity":"LocalDateTable_a"},{"Name":"b","Entity":"LocalDateTable_b"}],
            "Select":[level("s", "Year", true),
                {"Name":"Total","Measure":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Total"}}]});
        query["Select"].as_array_mut().unwrap().extend(extra);
        bindings(&single, &query, None).unwrap().fields[0].clone()
    };
    let found = table(vec![least("a", "key")]);
    assert_eq!(found["date_table"], "LocalDateTable_a");
    assert_eq!(found["variation"], json!(["Day", "Variation"]));
    assert!(table(vec![]).get("date_table").is_none());
    assert!(
        table(vec![least("a", "key"), least("b", "other")])
            .get("date_table")
            .is_none()
    );
}

#[test]
fn hierarchy_levels_keep_their_owner_and_sort_ascending_by_default() {
    let query = json!({"From":[{"Name":"g","Entity":"Geo"}],"Select":[level("g", "State", false)],
        "OrderBy":[{"Direction":2,"Expression":level("g", "State", false)}]});
    let single = json!({"projections":{"Category":[{"queryRef":"State"}]}});
    let fields = bindings(&single, &query, None).unwrap().fields;
    assert_eq!(
        fields[0],
        json!({"kind":"HierarchyLevel","entity":"Geo","property":"State","aggregation":null,
            "hierarchy":"Dates","role":"Category"})
    );
    assert_eq!(level_order(&fields), [json!({"index":0,"direction":"asc"})]);
    assert_eq!(
        order_by(&query, &fields, "").unwrap(),
        [json!({"index":0,"direction":"desc"})]
    );
    let mut broken = query;
    broken["Select"][0]["HierarchyLevel"]["Level"] = Value::Null;
    assert!(bindings(&single, &broken, None).is_none());
}

#[test]
fn a_trend_keeps_the_measure_that_sorts_it() {
    let field = |kind: &str, name: &str| json!({(kind):{"Expression":{"SourceRef":{"Source":"m"}},"Property":name}});
    let query = json!({"From":[{"Name":"m","Entity":"Metrics"}],"Select":[field("Column", "Year")],
        "OrderBy":[{"Direction":2,"Expression":field("Measure", "Rank")}]});
    let single = json!({"projections":{"TrendLine":[{"queryRef":"Metrics.Year"}]}});
    let fields = bindings(&single, &query, None).unwrap_or_default().fields;
    assert_eq!(
        order_by(&query, &fields, "kpi").unwrap(),
        [json!({"measure":"Rank","direction":"desc"})]
    );
    assert!(order_by(&query, &fields, "lineChart").unwrap().is_empty());
}

#[test]
fn a_bookmark_navigator_lists_the_bookmarks_of_its_group() {
    let bookmark = |name: &str| json!({"name":name,"displayName":format!("Go {name}"),"explorationState":{"activeSection":"p"}});
    let mut refused = bookmark("b");
    refused["explorationState"]["x"] = json!(1);
    let bookmarks = json!([{"name":"g","children":[bookmark("a"), refused]}, bookmark("c")]);
    let unsupported = "Go b bookmark state is not supported";
    for (group, expected) in [
        ("g", vec!["Go a ", unsupported]),
        ("", vec!["Go a ", unsupported, "Go c "]),
        ("other", vec![]),
    ] {
        let value = json!({"expr":{"Literal":{"Value":format!("'{group}'")}}});
        let visual = json!({"objects":{"bookmarks":[{"properties":{"bookmarkGroup":value}}]}});
        let found: Vec<String> =
            pbir_navigator(&visual, &bookmarks, &[("p".to_owned(), false)], "p")
                .iter()
                .map(|item| {
                    let reason = item["reason"].as_str().unwrap_or_default();
                    format!("{} {reason}", item["label"].as_str().unwrap())
                })
                .collect();
        assert_eq!(found, expected, "{group}");
    }
}

#[test]
fn forecasts_and_anomalies_leave_the_source_series() {
    let output = |name: &str| json!({"Name":name,"Column":{"Expression":{"TransformTableRef":{"Source":"output0"}},"Property":name}});
    let query = json!({"From":[{"Name":"s","Entity":"Sales"}],"Select":[output("Total"),output("forecastValue")],
        "Transform":[{"Algorithm":"Forecast",
            "Input":{"Table":{"Name":"input0","Columns":[{"Expression":{"Name":"Total",
                "Measure":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Total"}}}]}},
            "Output":{"Table":{"Name":"output0","Columns":[
                {"Expression":{"Name":"Total","Column":{"Expression":{"TransformTableRef":{"Source":"input0"}},"Property":"Total"}}},
                {"Expression":{"Name":"forecastValue","TransformOutputRoleRef":{"Role":"Forecast"}}}]}}}]});
    let binding = json!({"Primary":{"Groupings":[{"Projections":[0,1]}]}});
    let (source, grouping) = without_overlay(&query, &binding).unwrap();
    let single = json!({"projections":{"Y":[{"queryRef":"Total"}]}});
    let shape = bindings(&single, &source, Some(&grouping)).unwrap();
    assert_eq!(shape.fields[0]["property"], "Total");
    assert!(!shape.unsupported);
    let mut other = query;
    other["Transform"][0]["Algorithm"] = json!("Clustering");
    assert!(without_overlay(&other, &binding).is_none());
}

#[test]
fn range_slicers_show_the_column_behind_their_bounds() {
    let column =
        |name: &str| json!({"Column":{"Expression":{"SourceRef":{"Source":"p"}},"Property":name}});
    let query = |bound: &str| {
        json!({"From":[{"Name":"p","Entity":"Products"}],"Select":[
            {"Name":"Price","Column":column("Price")["Column"]},
            {"Name":"low","Aggregation":{"Function":3,"Expression":column("Price")}},
            {"Name":"high","Aggregation":{"Function":4,"Expression":column(bound)}}]})
    };
    let binding =
        json!({"Primary":{"Groupings":[{"Projections":[1,2]}]},"IncludeEmptyGroups":true});
    let shown = range_slicer(&query("Price"), &binding).unwrap();
    assert_eq!(shown["Primary"]["Groupings"][0]["Projections"], json!([0]));
    assert!(range_slicer(&query("Cost"), &binding).is_none());
}

#[test]
fn measure_and_ranking_filters_survive_projection() {
    let measure =
        json!({"Measure":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Revenue"}});
    let not = |value: &str| json!({"Not":{"Expression":{"Comparison":{"ComparisonKind":0,"Left":measure,"Right":{"Literal":{"Value":value}}}}}});
    let query = json!({"From":[{"Name":"s","Entity":"Sales","Type":0}],
        "Where":[{"Condition":{"Or":{"Left":not("0L"),"Right":not("null")}}}]});
    let result = projected_filters(&query, None).unwrap();
    assert_eq!(result[0]["field"]["Measure"]["Property"], "Revenue");
    assert!(
        result[0]["filter"]["Where"][0]["Condition"]
            .get("Or")
            .is_some()
    );
    let column = json!({"Column":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Region"}});
    let ranking = json!({"Version":2,"From":[
        {"Name":"sub","Type":2,"Expression":{"Subquery":{"Query":{"Version":2,
            "From":[{"Name":"s","Entity":"Sales","Type":0}],
            "Select":[{"Column":column["Column"],"Name":"any"}],
            "OrderBy":[{"Direction":2,"Expression":measure}],"Top":5}}}},
        {"Name":"s","Entity":"Sales","Type":0}],
        "Where":[{"Condition":{"In":{"Expressions":[column],"Table":{"SourceRef":{"Source":"sub"}}}}}]});
    let result = projected_filters(&ranking, None).unwrap();
    assert_eq!(result[0]["type"], "TopN");
    for (function, kind) in [(0, "TopN"), (5, "TopN"), (3, ""), (4, "")] {
        let mut summed = ranking.clone();
        summed["From"][0]["Expression"]["Subquery"]["Query"]["OrderBy"][0]["Expression"] = json!({"Aggregation":{"Function":function,
            "Expression":{"Column":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Units"}}}});
        let result = projected_filters(&summed, None);
        assert_eq!(
            result.map_or(json!(""), |found| found[0]["type"].clone()),
            kind
        );
    }
    let mut narrowed = ranking;
    narrowed["From"][0]["Expression"]["Subquery"]["Query"]["Where"] = json!([{}]);
    assert!(projected_filters(&narrowed, None).is_none());
}

#[test]
fn retains_shape_objects_and_bounded_deneb_literals() {
    let layout = json!({"sections":[{"name":"p","visualContainers":[{"config":{"name":"a","singleVisual":{"visualType":"shape","objects":{"fill":[]}}}},{"config":{"name":"b","singleVisual":{"visualType":"deneb7E15","objects":{"vega":[{"properties":{"jsonSpec":{"expr":{"Literal":{"Value":"'{}'"}}}}}]}}}}]}]});
    let projected =
        report_layout(&json!({"name":"synthetic","layout_json":layout.to_string()})).unwrap();
    let visuals = &projected["children"][0]["children"][0]["children"];
    assert_eq!(
        visuals[0]["raw_payload"]["visual"]["objects"]["fill"],
        json!([])
    );
    assert_eq!(visuals[1]["raw_payload"]["deneb_spec"], "'{}'");
}

#[test]
fn keeps_visible_bindings_when_query_groupings_have_hidden_projections() {
    let column = |name: &str| json!({"Name":name,"Column":{"Expression":{"SourceRef":{"Source":"s"}},"Property":name}});
    let query = json!({"From":[{"Name":"s","Entity":"Sales","Type":0}],
        "Select":[column("Month"),column("Hidden")]});
    let layout = json!({"sections":[{"name":"p","visualContainers":[{
        "config":{"name":"v","singleVisual":{"visualType":"tableEx",
            "projections":{"Values":[{"queryRef":"Month"}]}}},
        "query":{"Commands":[{"SemanticQueryDataShapeCommand":{"Query":query,
            "Binding":{"Primary":{"Groupings":[{"Projections":[0,1]}]}}}}]}
    }]}]});
    let projected =
        report_layout(&json!({"name":"synthetic","layout_json":layout.to_string()})).unwrap();
    let raw = &projected["children"][0]["children"][0]["children"][0]["raw_payload"];
    assert_eq!(raw["pbix_query_shape_unsupported"], true);
    assert_eq!(
        raw["pbix_bindings"],
        json!([{"kind":"Column","entity":"Sales","property":"Month","aggregation":null,"role":"Values"}])
    );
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
