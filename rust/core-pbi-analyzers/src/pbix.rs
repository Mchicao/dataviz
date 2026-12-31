use crate::{Failure, INVALID, Result, json_input, string};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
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

pub(crate) fn alias(value: &Value) -> Option<&str> {
    label(value, "").ok().filter(|value| !value.is_empty())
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
                    .insert(alias(&entry["Name"])?, identifier(&entry["Entity"])?)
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
        (Some(name), None) => aliases.get(alias(name)?).copied(),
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
            let reference = item["queryRef"].as_str().unwrap_or_default();
            if let Some(name) = identifier(&single["columnProperties"][reference]["displayName"]) {
                binding["display_name"] = json!(name);
            }
            if hides_level_total(&single["objects"], reference) {
                binding["hides_total"] = json!(true);
            }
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

fn hides_level_total(objects: &Value, reference: &str) -> bool {
    objects["subTotals"].as_array().is_some_and(|entries| {
        entries.iter().any(|entry| {
            entry["selector"]["metadata"] == reference
                && entry["properties"]["levelSubtotalEnabled"]["expr"]["Literal"]["Value"]
                    == "false"
        })
    })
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

const STYLE_LITERALS: [(&str, &str, &str); 21] = [
    ("tableEx", "total", "totals"),
    ("pivotTable", "subTotals", "rowSubtotals"),
    ("pivotTable", "subTotals", "columnSubtotals"),
    ("pivotTable", "subTotals", "perRowLevel"),
    ("pivotTable", "subTotals", "perColumnLevel"),
    ("pivotTable", "subTotals", "rowSubtotalsPosition"),
    ("pivotTable", "subTotals", "rowSubtotalsPositionV2"),
    ("pivotTable", "rowHeaders", "stepped"),
    ("pivotTable", "general", "layout"),
    ("slicer", "header", "show"),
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

const AXIS_OBJECTS: [&str; 2] = ["valueAxis", "categoryAxis"];
const LINE_PROPERTIES: [&str; 3] = ["lineChartType", "interpolationStep", "stepped"];

fn line_styles(objects: &Value) -> Option<Value> {
    let entries: Vec<Value> = objects["lineStyles"]
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let shape: Map<String, Value> = LINE_PROPERTIES
                .iter()
                .filter_map(|name| {
                    let value = entry["properties"].get(*name)?;
                    Some(((*name).to_owned(), value.clone()))
                })
                .collect();
            (!shape.is_empty()).then(|| json!({"properties": shape, "selector": entry["selector"]}))
        })
        .collect();
    (!entries.is_empty()).then_some(Value::Array(entries))
}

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

fn filter_level<'a>(
    field: &'a Value,
    aliases: &HashMap<&str, &'a str>,
) -> Option<(Target<'a>, &'a str)> {
    let level = &field["HierarchyLevel"];
    let hierarchy = &level["Expression"]["Hierarchy"];
    let owner = &hierarchy["Expression"];
    if level.as_object()?.len() != 2
        || level["Expression"].as_object()?.len() != 1
        || hierarchy.as_object()?.len() != 2
        || owner.as_object()?.len() != 1
        || owner["SourceRef"].as_object()?.len() != 1
    {
        return None;
    }
    Some((
        Target {
            kind: "Column",
            function: None,
            entity: source_entity(owner, aliases)?,
            property: identifier(&level["Level"])?,
        },
        identifier(&hierarchy["Hierarchy"])?,
    ))
}

fn ranking_filter(
    condition: &Value,
    query: &Value,
    aliases: &HashMap<&str, &str>,
    card: Option<Target<'_>>,
    hierarchy: Option<&str>,
) -> Option<Value> {
    let body = &condition["In"];
    let [column] = body["Expressions"].as_array()?.as_slice() else {
        return None;
    };
    let target = if let Some(name) = hierarchy {
        let target = card?;
        if column.as_object()?.len() != 1 || filter_level(column, aliases)? != (target, name) {
            return None;
        }
        target
    } else {
        filter_target(column, aliases)?
    };
    if body.as_object()?.len() != 2
        || target.kind != "Column"
        || target.function.is_some()
        || card.is_some_and(|field| field != target)
    {
        return None;
    }
    let name = alias(&body["Table"]["SourceRef"]["Source"])?;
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
    if let Some(name) = hierarchy {
        if select.as_object()?.len() != 2
            || select.get("Name").is_none()
            || filter_level(select, &sources)? != (target, name)
        {
            return None;
        }
    } else if filter_column(&json!({"Column":select["Column"]}), &sources)?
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

fn existence_filter(clause: &Value, aliases: &HashMap<&str, &str>) -> Option<Value> {
    let rows = clause["Condition"]["Exists"]["Expression"]["SourceRef"]["Source"].as_str()?;
    let kept = clause["Target"][0]["SourceRef"]["Source"].as_str()?;
    let clean = json!({
        "Condition":{"Exists":{"Expression":{"SourceRef":{"Source":rows}}}},
        "Target":[{"SourceRef":{"Source":kept}}]
    });
    if rows == kept || *clause != clean {
        return None;
    }
    Some(json!({"type":"Passthrough","filter":{
        "From":[
            {"Name":kept,"Entity":aliases.get(kept)?,"Type":0},
            {"Name":rows,"Entity":aliases.get(rows)?,"Type":0}
        ],
        "Where":[clean]
    }}))
}

fn projected_filters(query: &Value, owner: Option<&Value>) -> Option<Vec<Value>> {
    let aliases = sources(query)?;
    let mut card = None;
    let mut hierarchy = None;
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
            if field.get("HierarchyLevel").is_some() {
                if field.as_object()?.len() != 1 || card.is_some() {
                    return None;
                }
                let (target, name) = filter_level(field, &aliases)?;
                card = Some(target);
                hierarchy = Some(name);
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
        if hierarchy.is_some() || query.get("Where").is_some() {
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
        if clause["Condition"].get("Exists").is_some() {
            if card.is_some() || hierarchy.is_some() || result.len() >= 256 {
                return None;
            }
            result.push(existence_filter(clause, &aliases)?);
            continue;
        }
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
                result.push(ranking_filter(condition, query, &aliases, card, hierarchy)?);
            } else {
                result.push(filter_atom(condition, &aliases, card)?);
            }
        }
    }
    if let Some(name) = hierarchy {
        for filter in &mut result {
            filter["pbix_hierarchy"] = json!(name);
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

const CALCULATED_VALUE: &str = "…";

pub(crate) struct TextLine<'a> {
    pub(crate) paragraph: &'a Value,
    pub(crate) runs: Vec<(&'a Value, Cow<'a, str>)>,
}

pub(crate) struct TextBox<'a> {
    pub(crate) lines: Vec<TextLine<'a>>,
    pub(crate) has_calculated_values: bool,
    pub(crate) omits_lines: bool,
}

pub(crate) fn clean_run_text(raw: &str) -> Cow<'_, str> {
    if raw.contains('\u{feff}') {
        Cow::Owned(raw.replace('\u{feff}', ""))
    } else {
        Cow::Borrowed(raw)
    }
}

pub(crate) fn text_box(single: &Value) -> Option<TextBox<'_>> {
    let paragraphs = single["objects"]["general"][0]["properties"]["paragraphs"].as_array()?;
    let mut lines = Vec::new();
    let (mut has_calculated_values, mut has_text) = (false, false);
    let mut omits_lines = false;
    for paragraph in paragraphs {
        let source = paragraph["textRuns"].as_array()?;
        let mut runs = Vec::new();
        let (mut has_conditional, mut has_visible) = (false, false);
        for run in source {
            if let Some(raw) = run["value"].as_str() {
                let text = clean_run_text(raw);
                let visible = !text.trim().is_empty();
                has_text |= visible;
                has_visible |= visible;
                runs.push((run, text));
            } else if run["value"]["propertyIdentifier"].is_object() {
                has_calculated_values = true;
                has_visible = true;
                runs.push((run, CALCULATED_VALUE.into()));
            } else if run["cases"].is_array() {
                has_calculated_values = true;
                has_conditional = true;
            } else {
                return None;
            }
        }
        if !has_conditional || has_visible {
            lines.push(TextLine { paragraph, runs });
        } else {
            omits_lines = true;
        }
    }
    if has_calculated_values
        && container_title(single)["show"]["expr"]["Literal"]["Value"] == "true"
        && let Some(title) = title_text(single)
    {
        let heading = TextLine {
            paragraph: &Value::Null,
            runs: vec![(&Value::Null, title.into())],
        };
        lines.insert(0, heading);
    }
    (has_text || !has_calculated_values).then_some(TextBox {
        lines,
        has_calculated_values,
        omits_lines,
    })
}

pub fn text_box_title(single: &Value) -> Option<String> {
    let mut title = String::new();
    for line in text_box(single)?.lines {
        if !title.is_empty() {
            title.push('\n');
        }
        for (_, text) in line.runs {
            if title.len() + text.len() > 4096 || text.contains('\0') {
                return None;
            }
            title.push_str(&text);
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
        let shown = if let Some(name) = field["display_name"].as_str() {
            name.to_owned()
        } else if field["kind"] == SHARE {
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

pub fn visual_title(single: &Value, kind: &str) -> Option<String> {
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
    title_text(single)
}

fn container(single: &Value) -> &Value {
    single
        .get("vcObjects")
        .unwrap_or(&single["visualContainerObjects"])
}

fn container_title(single: &Value) -> &Value {
    &container(single)["title"][0]["properties"]
}

fn title_text(single: &Value) -> Option<String> {
    let properties = container_title(single);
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
const HIDDEN_PAGE: i64 = 1;
const UNSUPPORTED_STATE: &str = "bookmark state is not supported";
const DATA_STATE: &str = "bookmark changes data state";
const DISPLAY_STATE: &str = "bookmark changes display state";
const MISSING_PAGE: &str = "bookmark page is missing";
const OTHER_PAGE: &str = "bookmark changes a page that it does not open";
const SORT_STATE: &str = "bookmark sorts by a field that the visual does not show";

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
    resets_data: bool,
    reset_visuals: Option<BTreeSet<String>>,
    saved_filters: Vec<Value>,
    saved_sorts: Vec<Value>,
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

fn is_authored_card(saved: &Value, card: &Value) -> bool {
    saved["filter"].is_object()
        && saved.as_object().is_some_and(|saved| {
            saved
                .iter()
                .all(|(key, value)| card.get(key) == Some(value))
        })
}

fn authored_filters(saved: &Value, raw: &Value) -> Option<bool> {
    let entries = saved.get("byExpr")?.as_array()?;
    if saved.as_object()?.len() != 1 || entries.iter().any(|item| !item.is_object()) {
        return None;
    }
    let cards = embedded(raw)?;
    let mut active = cards
        .as_array()?
        .iter()
        .filter(|item| !item["filter"].is_null());
    for item in entries.iter().filter(|item| !item["filter"].is_null()) {
        if !is_authored_card(item, active.next()?) {
            return None;
        }
    }
    Some(active.next().is_none())
}

fn saved_filter(card: &Value, visual: &str, is_slicer: bool) -> Option<Value> {
    let query = &card["filter"];
    let [clause] = query["Where"].as_array()?.as_slice() else {
        return None;
    };
    let condition = &clause["Condition"];
    let is_list = condition["In"]["Values"].is_array();
    if clause.as_object()?.len() != 1
        || !is_list && !condition["Comparison"]["Right"]["Literal"].is_object()
    {
        return None;
    }
    let mut projected = projected_filters(query, Some(card))?;
    let filter = projected.pop().filter(|_| projected.is_empty())?;
    (filter["field"]["Column"].is_object() && filter.get("pbix_hierarchy").is_none()).then(|| {
        json!({"visual": visual, "slicer": is_slicer, "field": filter["field"], "filter": filter["filter"]})
    })
}

fn added_filters(saved: &Value, raw: &Value, visual: &str) -> Option<Vec<Value>> {
    let entries = saved.get("byExpr")?.as_array()?;
    if saved.as_object()?.len() != 1 || entries.iter().any(|item| !item.is_object()) {
        return None;
    }
    let cards = embedded(raw)?;
    let mut active = cards
        .as_array()?
        .iter()
        .filter(|item| !item["filter"].is_null())
        .peekable();
    let mut added = Vec::new();
    for item in entries.iter().filter(|item| !item["filter"].is_null()) {
        if active
            .next_if(|card| is_authored_card(item, card))
            .is_none()
        {
            added.push(saved_filter(item, visual, false)?);
        }
    }
    active.next().is_none().then_some(added)
}

fn chosen_filter(value: &Value, entries: &Value, authored: &Value, visual: &str) -> Option<Value> {
    let mut chosen = entries
        .as_array()?
        .iter()
        .filter(|entry| entry["properties"].get("filter").is_some());
    let entry = chosen.next().filter(|_| chosen.next().is_none())?;
    (entry.get("selector").is_none() && is_slicer(authored))
        .then(|| saved_filter(value, visual, true))?
}

fn is_slicer(single: &Value) -> bool {
    matches!(
        single["visualType"].as_str(),
        Some("slicer" | "advancedSlicerVisual")
    )
}

fn matches_query(saved: &Value, definition: &Value, aliases: &HashMap<&str, &str>) -> bool {
    match (saved, definition) {
        (Value::Object(a), Value::Object(b)) => {
            if let Some(source) = b.get("SourceRef") {
                return b.len() == 1
                    && a.len() == 1
                    && source.as_object().is_some_and(|s| s.len() == 1)
                    && saved["SourceRef"].as_object().is_some_and(|s| s.len() == 1)
                    && source_entity(definition, aliases)
                        .is_some_and(|entity| saved["SourceRef"]["Entity"] == entity);
            }
            a.len() == b.len()
                && a.iter().all(|(key, value)| {
                    b.get(key)
                        .is_some_and(|other| matches_query(value, other, aliases))
                })
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| matches_query(x, y, aliases))
        }
        _ => saved == definition,
    }
}

fn authored_query(key: &str, saved: &Value, (visual, container): (&Value, &Value)) -> Option<bool> {
    if visual.get("prototypeQuery").is_none() && visual["query"].is_object() {
        return pbir_query_agrees(key, saved, &visual["query"]);
    }
    if !query_agrees(key, saved, visual, &visual["prototypeQuery"])? {
        return Some(false);
    }
    let data = embedded(&container["query"])?;
    let command = &data["Commands"][0]["SemanticQueryDataShapeCommand"]["Query"];
    if command.is_null() || (key == "orderBy" && command.get("OrderBy").is_none()) {
        return Some(true);
    }
    query_agrees(key, saved, visual, command)
}

fn pbir_query_agrees(key: &str, saved: &Value, query: &Value) -> Option<bool> {
    let state = query["queryState"].as_object()?;
    let aliases = HashMap::new();
    if key == "orderBy" {
        let definition = &query["sortDefinition"];
        let [saved, defined] = [
            saved.as_array()?,
            definition.get("sort").and_then(Value::as_array)?,
        ];
        let direction = |item: &Value| match item["Direction"].as_u64() {
            Some(1) => "Ascending",
            Some(2) => "Descending",
            _ => "",
        };
        return Some(
            !saved.is_empty()
                && saved.len() == defined.len()
                && saved.iter().zip(defined).all(|(saved, item)| {
                    matches_query(&saved["Expression"], &item["field"], &aliases)
                        && item["direction"] == direction(saved)
                }),
        );
    }
    let saved = saved.as_object()?;
    let mut roles = 0;
    for (role, bucket) in state {
        let items = bucket["projections"].as_array()?;
        if !items.iter().any(|item| item["active"].is_boolean()) {
            continue;
        }
        let chosen = items.iter().any(|item| item["active"] == true);
        let active: Vec<&Value> = items
            .iter()
            .filter(|item| item["active"] != false && (!chosen || item["active"] == true))
            .map(|item| &item["field"])
            .collect();
        let Some(found) = saved.get(role).and_then(Value::as_array) else {
            return Some(false);
        };
        if active.is_empty()
            || found.len() != active.len()
            || !found
                .iter()
                .zip(active)
                .all(|(saved, field)| matches_query(saved, field, &aliases))
        {
            return Some(false);
        }
        roles += 1;
    }
    Some(roles > 0 && roles == saved.len())
}

fn authored_fields(single: &Value, container: &Value) -> Option<Vec<Value>> {
    if single.get("prototypeQuery").is_none() && single["query"].is_object() {
        let mut fields = Vec::new();
        for (role, bucket) in single["query"]["queryState"].as_object()? {
            for item in bucket["projections"].as_array()? {
                let mut field = projection(&item["field"], &HashMap::new())?;
                field["role"] = json!(role);
                fields.push(field);
            }
        }
        return (!fields.is_empty()).then_some(fields);
    }
    let data = embedded(&container["query"])?;
    let shape = &data["Commands"][0]["SemanticQueryDataShapeCommand"];
    let resolved = without_overlay(&shape["Query"], &shape["Binding"]);
    let (command, grouping) = resolved.as_ref().map_or(
        (
            &shape["Query"],
            shape.get("Binding").filter(|binding| !binding.is_null()),
        ),
        |(query, binding)| (query, Some(binding)),
    );
    let command = if command.is_null() {
        &single["prototypeQuery"]
    } else {
        command
    };
    let range = grouping
        .filter(|_| single["visualType"] == "slicer")
        .and_then(|grouping| range_slicer(command, grouping));
    Some(bindings(single, command, range.as_ref().or(grouping))?.fields)
}

fn saved_order(
    saved: &Value,
    authored: (&Value, &Value),
    visual: &str,
) -> Checked<Option<Vec<Value>>> {
    let items = saved.as_array().ok_or(DATA_STATE)?;
    if items.is_empty() || authored_query("orderBy", saved, authored) == Some(true) {
        return Ok(Some(Vec::new()));
    }
    let fields = authored_fields(authored.0, authored.1).ok_or(SORT_STATE)?;
    let empty = HashMap::new();
    let aliases = sources(&authored.0["prototypeQuery"]).unwrap_or(empty);
    let mut keys = Vec::new();
    for item in items {
        let direction = match item["Direction"].as_u64() {
            Some(1) => "asc",
            Some(2) => "desc",
            _ => return Err(SORT_STATE),
        };
        let field = projection(&item["Expression"], &aliases).ok_or(SORT_STATE)?;
        let index = fields
            .iter()
            .position(|binding| same_projection(binding, &field))
            .ok_or(SORT_STATE)?;
        if !keys.iter().any(|key: &Value| key["index"] == index) {
            keys.push(json!({"index": index, "direction": direction}));
        }
    }
    Ok(Some(vec![json!({"visual": visual, "keys": keys})]))
}

fn query_agrees(key: &str, saved: &Value, visual: &Value, query: &Value) -> Option<bool> {
    let aliases = sources(query)?;
    if key == "orderBy" {
        return Some(
            !saved.as_array()?.is_empty() && matches_query(saved, query.get("OrderBy")?, &aliases),
        );
    }
    let mut fields = HashMap::new();
    for field in query["Select"].as_array()? {
        let mut expression = field.as_object()?.clone();
        expression.remove("Name");
        if fields
            .insert(identifier(&field["Name"])?, Value::Object(expression))
            .is_some()
        {
            return None;
        }
    }
    let mut count = 0;
    for (role, bindings) in visual["projections"].as_object()? {
        let mut index = 0;
        for binding in bindings.as_array()? {
            if binding["active"] != true {
                continue;
            }
            let field = fields.get(identifier(&binding["queryRef"])?)?;
            if !matches_query(saved[role].get(index)?, field, &aliases) {
                return None;
            }
            index += 1;
        }
        if index > 0 {
            if index != saved[role].as_array()?.len() {
                return None;
            }
            count += 1;
        }
    }
    Some(count > 0 && count == saved.as_object()?.len())
}

fn authored_page<'a>(report: &Report<'a>, page_id: &str) -> &'a Value {
    let page = report.pages.iter().enumerate().find(|(index, page)| {
        label(&page["name"], &format!("section_{index}")).is_ok_and(|id| id == page_id)
    });
    page.map_or(&Value::Null, |(_, page)| page)
}

fn authored_visuals(page: &Value) -> HashMap<String, (Value, &Value)> {
    page["visualContainers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|visual| {
            let mut config = embedded(&visual["config"])?.into_owned();
            let name = config["name"].as_str()?.to_owned();
            Some((name, (config.get_mut("singleVisual")?.take(), visual)))
        })
        .collect()
}

fn has_slicer_filter(objects: &Value) -> bool {
    objects["general"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|entry| entry["properties"]["filter"].is_object())
}

struct Saved<'a> {
    visual: &'a str,
    filters: Option<&'a mut Vec<Value>>,
    sorts: Option<&'a mut Vec<Value>>,
}

impl Saved<'_> {
    fn add(&mut self, found: Option<Vec<Value>>, sorts: bool) -> Checked<()> {
        let mut found = found.ok_or(DATA_STATE)?;
        let kept = if sorts {
            &mut self.sorts
        } else {
            &mut self.filters
        };
        match kept {
            Some(items) => items.append(&mut found),
            None if found.is_empty() => {}
            None => return Err(DATA_STATE),
        }
        Ok(())
    }
}

fn changed_objects(
    objects: &Value,
    authored: &Value,
    data: bool,
    display: bool,
    saved: &mut Saved<'_>,
) -> Checked<()> {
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
                    let unchanged = authored["objects"][card].as_array().is_some_and(|items| {
                        items.iter().any(|item| {
                            item.get("selector") == entry.get("selector")
                                && item["properties"].get(name) == Some(value)
                        })
                    });
                    if card == "general" && name == "filter" {
                        if data && !unchanged {
                            let chosen = chosen_filter(value, entries, authored, saved.visual);
                            saved.add(chosen.map(|filter| vec![filter]), false)?;
                        }
                        continue;
                    }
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
    authored: impl Fn() -> (&'a Value, &'a Value),
    data: bool,
    display: bool,
    mut saved: Saved<'_>,
) -> Checked<bool> {
    let mut hidden = false;
    for (key, value) in visual.as_object().ok_or(UNSUPPORTED_STATE)? {
        match key.as_str() {
            "filters" if data && !neutral_filters(value) => {
                saved.add(
                    added_filters(value, &authored().1["filters"], saved.visual),
                    false,
                )?;
            }
            "filters" => {}
            "singleVisual" => {
                for (name, item) in value.as_object().ok_or(UNSUPPORTED_STATE)? {
                    match name.as_str() {
                        "visualType" => {}
                        "objects" if empty_object(item) || !(data || display) => {}
                        "objects" => {
                            changed_objects(item, authored().0, data, display, &mut saved)?;
                        }
                        "display" if display => match item["mode"].as_str() {
                            Some("hidden") => hidden = true,
                            _ => return Err(DISPLAY_STATE),
                        },
                        "display" => {}
                        "activeProjections"
                            if data && authored_query(name, item, authored()) == Some(true) => {}
                        "orderBy" if data => {
                            saved.add(saved_order(item, authored(), saved.visual)?, true)?;
                        }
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
    let opens = match state.get("activeSection").and_then(Value::as_str) {
        Some(section) if !stays => section,
        _ => page_id,
    };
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
                        continue;
                    }
                    let page = LazyCell::new(|| authored_page(report, name));
                    let authored = LazyCell::new(|| authored_visuals(*page));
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
                                        || {
                                            authored.get(id).map_or(
                                                (&Value::Null, &Value::Null),
                                                |(single, container)| (single, *container),
                                            )
                                        },
                                        data,
                                        display,
                                        Saved {
                                            visual: id,
                                            filters: (name == opens)
                                                .then_some(&mut effect.saved_filters),
                                            sorts: (name == opens)
                                                .then_some(&mut effect.saved_sorts),
                                        },
                                    )?;
                                    if display {
                                        effect.set(id, hidden);
                                    }
                                }
                            }
                            "filters"
                                if data
                                    && !neutral_filters(item)
                                    && authored_filters(item, &page["filters"]) != Some(true) =>
                            {
                                return Err(DATA_STATE);
                            }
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
        let Some(section) = report.sections.get(target) else {
            return Ok(BookmarkEffect {
                target: Some(target.to_owned()),
                ..Default::default()
            });
        };
        if section.kind == TOOLTIP_PAGE {
            return Err(MISSING_PAGE);
        }
        effect.target = Some(target.to_owned());
    }
    let opened = effect.target.as_deref().unwrap_or(page_id);
    if changed_pages.iter().any(|page| *page != opened) {
        return Err(OTHER_PAGE);
    }
    if data && let Some(saved) = state.get("sections").and_then(|pages| pages.get(opened)) {
        for (id, (single, _)) in authored_visuals(authored_page(report, opened)) {
            let kept = &saved["visualContainers"][id.as_str()]["singleVisual"]["objects"]["merge"];
            if is_slicer(&single)
                && targets
                    .as_ref()
                    .is_none_or(|targets| targets.contains(id.as_str()))
                && has_slicer_filter(&single["objects"])
                && !has_slicer_filter(kept)
            {
                return Err(DATA_STATE);
            }
        }
        effect.resets_data = true;
        effect.reset_visuals = targets.map(|names| names.into_iter().map(str::to_owned).collect());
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
            if effect.resets_data {
                found["resets_data"] = json!(true);
                if let Some(names) = effect.reset_visuals {
                    found["reset_visuals"] = json!(names);
                }
                if !effect.saved_filters.is_empty() {
                    found["saved_filters"] = json!(effect.saved_filters);
                }
                if !effect.saved_sorts.is_empty() {
                    found["saved_sorts"] = json!(effect.saved_sorts);
                }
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

fn pbir_cards(owner: &Value) -> Value {
    let cards = owner["filterConfig"]["filters"].as_array();
    cards
        .into_iter()
        .flatten()
        .map(|filter| {
            let mut card = filter.clone();
            card["expression"] = filter["field"].clone();
            card["howCreated"] = match filter["howCreated"].as_str() {
                Some("Auto") => json!(0),
                Some("User") => json!(1),
                _ => Value::Null,
            };
            card
        })
        .collect()
}

pub fn pbir_layout(page: &Value, visuals: &[&Value]) -> Value {
    let containers: Vec<Value> = visuals
        .iter()
        .map(|visual| {
            json!({
                "config": {"name": visual["name"], "singleVisual": visual["visual"]},
                "filters": pbir_cards(visual),
            })
        })
        .collect();
    json!({
        "name": page["name"],
        "type": page["type"],
        "filters": pbir_cards(page),
        "visualContainers": containers,
    })
}

fn pbir_report<'a>(pages: &'a [Value], bookmarks: &'a Value) -> Report<'a> {
    let sections = pages
        .iter()
        .filter_map(|page| {
            let is_tooltip = page["type"] == "Tooltip";
            let section = Section {
                kind: if is_tooltip { TOOLTIP_PAGE } else { 0 },
                drillthrough: None,
            };
            Some((page["name"].as_str()?.to_owned(), section))
        })
        .collect();
    Report {
        sections,
        pages,
        bookmarks,
    }
}

pub fn pbir_navigator(
    visual: &Value,
    bookmarks: &Value,
    pages: &[Value],
    page_id: &str,
) -> Vec<Value> {
    navigator_actions(visual, &pbir_report(pages, bookmarks), page_id)
}

pub fn pbir_action(
    visual: &Value,
    bookmarks: &Value,
    pages: &[Value],
    page_id: &str,
) -> Option<Value> {
    visual_action(&visual["visual"], &pbir_report(pages, bookmarks), page_id)
}

fn visual_action(single: &Value, report: &Report, page_id: &str) -> Option<Value> {
    let mut properties = serde_json::Map::new();
    for entry in container(single)["visualLink"].as_array()? {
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
        "ClearAllSlicers" => action("clear_filters", None, vec![], None),
        "ApplyAllSlicers" => action("apply_filters", None, vec![], None),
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

use crate::theme::background_payload;

fn page_payload(page: &Value) -> Value {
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
    let mut payload = Map::new();
    if !rules.is_empty() {
        payload.insert("visualInteractions".to_owned(), rules.into());
    }
    if config["visibility"] == HIDDEN_PAGE {
        payload.insert("visibility".to_owned(), "HiddenInViewMode".into());
    }
    if let Some(bg) = background_payload(&config["objects"]["background"][0]["properties"], false) {
        payload.insert("pbix_background".to_owned(), bg);
    }
    if let Some(outspace) =
        background_payload(&config["objects"]["outspace"][0]["properties"], false)
    {
        payload.insert("pbix_outspace".to_owned(), outspace);
    }
    let pictures: Map<String, Value> = ["background", "outspace"]
        .into_iter()
        .filter_map(|key| {
            let picture = &config["objects"][key][0]["properties"]["image"];
            picture
                .is_object()
                .then(|| (key.to_owned(), picture.clone()))
        })
        .collect();
    if !pictures.is_empty() {
        payload.insert("pbix_page_images".to_owned(), pictures.into());
    }
    if payload.is_empty() {
        Value::Null
    } else {
        payload.into()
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
    let mut position = geometry(visual, &["x", "y", "width", "height", "z"])?;
    let flat = visual
        .get("tabOrder")
        .filter(|value| value.as_f64().is_some_and(f64::is_finite));
    let desktop = config["layouts"]
        .as_array()
        .and_then(|layouts| layouts.iter().find(|layout| layout["id"] == 0))
        .and_then(|layout| layout["position"].get("tabOrder"));
    if desktop.is_some() && position.get("z").is_none() {
        position["z"] = flat.cloned().unwrap_or_else(|| json!(0));
    }
    if let Some(order) = desktop
        .or(flat)
        .filter(|value| value.as_f64().is_some_and(f64::is_finite))
    {
        position["tabOrder"] = order.clone();
    }
    if matches!(kind, "shape" | "basicShape") && single["objects"].is_object() {
        position["visual"] = json!({"objects":single["objects"]});
    }
    let axes = AXIS_OBJECTS
        .into_iter()
        .filter(|_| kind.ends_with("Chart"))
        .map(|object| (object, "invertAxis"));
    let mut style: Map<String, Value> = STYLE_LITERALS
        .iter()
        .filter(|(native, _, _)| {
            kind == *native || (*native == "slicer" && kind.starts_with("ChicletSlicer"))
        })
        .map(|(_, object, property)| (*object, *property))
        .chain(axes)
        .filter_map(|(object, property)| {
            let entries = single["objects"][object].as_array()?;
            let entry = entries
                .iter()
                .find(|entry| {
                    entry["selector"].is_null() && !entry["properties"][property].is_null()
                })
                .or_else(|| entries.first())?;
            let value = &entry["properties"][property]["expr"]["Literal"]["Value"];
            let text = value.as_str().filter(|text| text.len() <= 64)?;
            Some((format!("{object}.{property}"), json!(text)))
        })
        .collect();
    if let Some(lines) = line_styles(&single["objects"]).filter(|_| kind.ends_with("Chart")) {
        style.insert("lineStyles".to_owned(), lines);
    }
    style.extend(crate::theme::text_style(single));
    if !style.is_empty() {
        position["pbix_style"] = Value::Object(style);
    }
    if let Some(bg) = crate::theme::visual_payload(config) {
        position["pbix_background"] = bg;
    }
    if let Some(format) = crate::formatting::native_format(single) {
        position["pbix_format"] = format;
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
    let mut data = layout_json(string(&payload["layout_json"])?)?;
    if let Some(sections) = data.get_mut("sections").and_then(Value::as_array_mut) {
        sections.sort_by_key(|page| page["ordinal"].as_i64().unwrap_or(0));
    }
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
            page_payload(page),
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
fn a_renamed_projection_keeps_the_name_of_the_visual() {
    let query = json!({"From":[{"Name":"s","Entity":"Sales","Type":0}],
        "Select":[{"Name":"Sales.Month","Column":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Month"}},
                  {"Name":"Sales.Profit","Measure":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Profit"}}]});
    let single = json!({"projections":{"Category":[{"queryRef":"Sales.Month"}],"Y":[{"queryRef":"Sales.Profit"}]},
        "columnProperties":{"Sales.Profit":{"displayName":"Total Profit"},"Sales.Month":{"formatString":"0"}}});
    let spaced = query.to_string().replace("\"s\"", "\" \"");
    let spaced = serde_json::from_str(&spaced).unwrap();
    let shape = bindings(&single, &spaced, None).unwrap();
    assert_eq!(
        shape.fields,
        bindings(&single, &query, None).unwrap().fields
    );
    let names: Vec<&Value> = shape
        .fields
        .iter()
        .map(|field| &field["display_name"])
        .collect();
    assert_eq!(names, [&Value::Null, &json!("Total Profit")]);
    assert_eq!(
        bound_chart_title(&shape.fields).as_deref(),
        Some("Total Profit · Month")
    );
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
fn bookmark_accepts_only_the_authored_query_and_filters() {
    let field = json!({"Column":{"Expression":{"SourceRef":{"Source":"s"}},"Property":"Region"}});
    let mut selected = field.clone();
    selected["Name"] = json!("original");
    let single = json!({
        "prototypeQuery":{"From":[{"Name":"s","Entity":"Sales","Type":0}],"Select":[selected],"OrderBy":[{"Direction":1,"Expression":field}]},
        "projections":{"Category":[{"queryRef":"original","active":true}]}
    });
    let card = json!({"filter":{"Where":[{"Condition":{"In":{"Values":[[{"Literal":{"Value":"'East'"}}]]}}}]}});
    let mut locked = card.clone();
    locked["isLockedInViewMode"] = json!(true);
    let filters = json!([locked]).to_string();
    let page = json!({"name":"p","filters":filters,"visualContainers":[{"filters":filters,"config":{"name":"v","singleVisual":single}}]});
    let report = Report {
        sections: HashMap::from([("p".to_owned(), section(&page))]),
        pages: std::slice::from_ref(&page),
        bookmarks: &Value::Null,
    };
    let saved =
        json!({"Column":{"Expression":{"SourceRef":{"Entity":"Sales"}},"Property":"Region"}});
    let visual = json!({"filters":{"byExpr":[card]},"singleVisual":{"orderBy":[{"Direction":1,"Expression":saved}],"activeProjections":{"Category":[saved]},"display":{"mode":"hidden"}}});
    let action = |visual: &Value, filter: &Value| {
        let bookmark = json!({"explorationState":{"activeSection":"p","sections":{"p":{"filters":{"byExpr":[filter]},"visualContainers":{"v":visual}}}}});
        bookmark_action(Some(&bookmark), &report, "p")
    };
    let accepted = action(&visual, &card);
    assert!(accepted["reason"].is_null());
    assert_eq!(accepted["visibility"]["hidden"], json!(["v"]));
    let mut command = single["prototypeQuery"].clone();
    command["OrderBy"][0]["Direction"] = json!(2);
    let container =
        json!({"query":{"Commands":[{"SemanticQueryDataShapeCommand":{"Query":command}}]}});
    assert_ne!(
        authored_query(
            "orderBy",
            &visual["singleVisual"]["orderBy"],
            (&single, &container)
        ),
        Some(true)
    );
    let changed = json!({"filter":{"Where":[]}});
    assert_eq!(action(&visual, &changed)["reason"], DATA_STATE);
    for (path, value) in [
        ("/filters/byExpr/0", changed),
        (
            "/singleVisual/activeProjections/Category/0/Column/Expression/SourceRef/Entity",
            json!("Other"),
        ),
    ] {
        let mut different = visual.clone();
        *different.pointer_mut(path).unwrap() = value;
        assert_eq!(action(&different, &card)["reason"], DATA_STATE);
    }
    let mut reordered = visual.clone();
    reordered["singleVisual"]["orderBy"][0]["Direction"] = json!(2);
    assert_eq!(
        action(&reordered, &card)["saved_sorts"],
        json!([{"visual": "v", "keys": [{"index": 0, "direction": "desc"}]}])
    );
    let mut expanded = visual;
    expanded["singleVisual"]["expansionStates"] = json!([]);
    assert_eq!(action(&expanded, &card)["reason"], DATA_STATE);
}

#[test]
fn bookmark_with_data_returns_its_visuals_to_the_authored_state() {
    let filter = |region: &str| json!({"filter":{"Where":[{"Condition":{"In":{"Values":[[{"Literal":{"Value":region}}]]}}}]}});
    let general = |region: &str| json!({"general":[{"properties":{"filter":filter(region)}}]});
    let page = json!({"name":"p","visualContainers":[
        {"config":{"name":"s","singleVisual":{"visualType":"slicer","objects":general("'East'")}}},
        {"config":{"name":"v","singleVisual":{"visualType":"card"}}}
    ]});
    let report = Report {
        sections: HashMap::from([("p".to_owned(), section(&page))]),
        pages: std::slice::from_ref(&page),
        bookmarks: &Value::Null,
    };
    let action = |options: Value, slicer: Value| {
        let bookmark = json!({"options":options,"explorationState":{"activeSection":"p","sections":{"p":{"visualContainers":{"s":slicer}}}}});
        bookmark_action(Some(&bookmark), &report, "p")
    };
    let saved = |region: &str| json!({"singleVisual":{"objects":{"merge":general(region)}}});
    let only = |name: &str| json!({"applyOnlyToTargetVisuals":true,"targetVisualNames":[name]});
    let all = action(json!({}), saved("'East'"));
    assert_eq!(all["resets_data"], true);
    assert!(all["reason"].is_null() && all.get("reset_visuals").is_none());
    assert_eq!(
        action(only("s"), saved("'East'"))["reset_visuals"],
        json!(["s"])
    );
    assert_eq!(action(only("v"), json!({}))["reset_visuals"], json!(["v"]));
    let quiet = action(json!({"suppressData":true}), saved("'West'"));
    assert!(quiet["reason"].is_null() && quiet.get("resets_data").is_none());
    for refused in [saved("'West'"), json!({})] {
        assert_eq!(action(json!({}), refused)["reason"], DATA_STATE);
    }
}

#[cfg(test)]
fn region_query(condition: Value) -> Value {
    json!({"Version":2,"From":[{"Name":"f","Entity":"Geo","Type":0}],"Where":[{"Condition":condition}]})
}

#[cfg(test)]
fn region_list(values: &[&str]) -> Value {
    let column = json!({"Column":{"Expression":{"SourceRef":{"Source":"f"}},"Property":"Region"}});
    let rows: Vec<Value> = values
        .iter()
        .map(|value| json!([{"Literal":{"Value":value}}]))
        .collect();
    json!({"In":{"Expressions":[column],"Values":rows}})
}

#[cfg(test)]
fn region_card(condition: Value) -> Value {
    let column =
        json!({"Column":{"Expression":{"SourceRef":{"Entity":"Geo"}},"Property":"Region"}});
    json!({"name":"f","type":"Categorical","expression":column,"howCreated":1,"filter":region_query(condition)})
}

#[test]
fn bookmark_carries_the_slicer_values_it_saved() {
    let general = |condition: Value| json!({"general":[{"properties":{"filter":{"filter":region_query(condition)}}}]});
    let east = region_list(&["'East'"]);
    let west = region_list(&["'West'", "'South'"]);
    let after = |kind: u8| json!({"Comparison":{"ComparisonKind":kind,"Left":west["In"]["Expressions"][0],"Right":{"Literal":{"Value":"'M'"}}}});
    for native in ["slicer", "advancedSlicerVisual"] {
        let page = |name: &str| {
            json!({"name":name,"visualContainers":[
                {"config":{"name":"s","singleVisual":{"visualType":native,"objects":general(east.clone())}}},
                {"config":{"name":"v","singleVisual":{"visualType":"card"}}}
            ]})
        };
        let pages = [page("p"), page("q")];
        let report = Report {
            sections: HashMap::from([
                ("p".to_owned(), section(&pages[0])),
                ("q".to_owned(), section(&pages[1])),
            ]),
            pages: &pages,
            bookmarks: &Value::Null,
        };
        let action = |options: Value, page: &str, visual: &str, objects: Value| {
            let state = json!({visual:{"singleVisual":{"objects":{"merge":objects}}}});
            let sections = json!({page:{"visualContainers":state}});
            let bookmark = json!({"options":options,"explorationState":{"activeSection":"p","sections":sections}});
            bookmark_action(Some(&bookmark), &report, "p")
        };
        let returned = action(json!({}), "p", "s", general(east.clone()));
        assert!(returned["reason"].is_null() && returned.get("saved_filters").is_none());
        for condition in [west.clone(), after(1)] {
            let saved = action(json!({}), "p", "s", general(condition.clone()));
            assert!(saved["reason"].is_null(), "{saved}");
            assert_eq!(saved["resets_data"], true);
            let [filter] = saved["saved_filters"].as_array().unwrap().as_slice() else {
                panic!("{saved}")
            };
            assert_eq!(
                (&filter["visual"], &filter["slicer"]),
                (&json!("s"), &json!(true))
            );
            assert_eq!(filter["field"]["Column"]["Property"], "Region");
            assert_eq!(filter["filter"]["Where"][0]["Condition"], condition);
        }
        let mut selected = general(west.clone());
        selected["general"][0]["selector"] = json!({"id":"default"});
        let mut twice = general(west.clone());
        twice["general"] = json!([twice["general"][0], twice["general"][0]]);
        let mut pair = west.clone();
        pair["In"]["Expressions"] =
            json!([west["In"]["Expressions"][0], west["In"]["Expressions"][0]]);
        let refused = [
            selected,
            twice,
            json!({}),
            general(pair),
            general(json!({"Not":{"Expression":west}})),
            general(json!({"And":{"Left":after(1),"Right":after(3)}})),
            general(
                json!({"Comparison":{"ComparisonKind":1,"Left":west["In"]["Expressions"][0],"Right":{"DateSpan":{}}}}),
            ),
        ];
        for objects in refused {
            assert_eq!(
                action(json!({}), "p", "s", objects.clone())["reason"],
                DATA_STATE,
                "{objects}"
            );
        }
        for (page, visual) in [("q", "s"), ("p", "v"), ("p", "gone")] {
            let found = action(json!({}), page, visual, general(west.clone()));
            assert_eq!(found["reason"], DATA_STATE, "{page} {visual}");
            assert!(!found.to_string().contains("West"));
        }
        let quiet = action(
            json!({"suppressData":true}),
            "p",
            "s",
            general(west.clone()),
        );
        assert!(quiet["reason"].is_null() && quiet.get("saved_filters").is_none());
        let only = json!({"applyOnlyToTargetVisuals":true,"targetVisualNames":["v"]});
        let elsewhere = action(only, "p", "s", general(west.clone()));
        assert!(elsewhere["reason"].is_null() && elsewhere.get("saved_filters").is_none());
    }
}

#[test]
fn bookmark_adds_visual_filters_only_beside_unchanged_ones() {
    let authored = region_card(region_list(&["'East'", "'West'"]));
    let added = region_card(region_list(&["'West'"]));
    let page = json!({"name":"p","filters":[],"visualContainers":[
        {"filters":[authored],"config":{"name":"v","singleVisual":{"visualType":"card"}}}
    ]});
    let report = Report {
        sections: HashMap::from([("p".to_owned(), section(&page))]),
        pages: std::slice::from_ref(&page),
        bookmarks: &Value::Null,
    };
    let state = |filters: Value| {
        let bookmark = json!({"explorationState":{"activeSection":"p","sections":{"p":{"visualContainers":{"v":{"filters":filters}}}}}});
        bookmark_action(Some(&bookmark), &report, "p")
    };
    let kept = state(json!({"byExpr":[authored]}));
    assert!(kept["reason"].is_null() && kept.get("saved_filters").is_none());
    for order in [[&authored, &added], [&added, &authored]] {
        let found = state(json!({"byExpr":order}));
        assert!(found["reason"].is_null(), "{found}");
        let filters = found["saved_filters"].as_array().unwrap();
        assert_eq!(filters.len(), 1);
        assert_eq!(filters[0]["slicer"], false);
        assert_eq!(filters[0]["filter"]["Where"], added["filter"]["Where"]);
    }
    let mut ranking = added.clone();
    ranking["filter"]["Where"][0]["Condition"] = json!({"In":{"Expressions":[],"Table":{}}});
    for refused in [
        json!({"byExpr":[added]}),
        json!({"byExpr":[authored, ranking]}),
        json!({"byExpr":[authored, added],"byName":[added]}),
    ] {
        assert_eq!(state(refused)["reason"], DATA_STATE);
    }
    let filters = json!({"byExpr":[added]});
    for state in [
        json!({"activeSection":"p","filters":filters,"sections":{}}),
        json!({"activeSection":"p","sections":{"p":{"filters":filters}}}),
    ] {
        let bookmark = json!({"explorationState":state});
        assert_eq!(
            bookmark_action(Some(&bookmark), &report, "p")["reason"],
            DATA_STATE
        );
    }
}

#[test]
fn bookmark_ignores_deleted_sections_and_keeps_the_destination() {
    for target in ["p", "gone"] {
        let mut sections = json!({"old":{"visualContainers":{"removed":{}}}});
        if target == "gone" {
            sections["p"] = json!({"visualContainers":{"other":{}}});
        }
        let bookmarks = json!([{"name":"a","displayName":"Go","explorationState":{"activeSection":target,"sections":sections}}]);
        let actions = pbir_navigator(&json!({}), &bookmarks, &[json!({"name":"p"})], "p");
        assert_eq!(
            actions[0],
            json!({"kind":"bookmark","target_page":target,"fields":[],"reason":null,"label":"Go"})
        );
    }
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
        let found: Vec<String> = pbir_navigator(&visual, &bookmarks, &[json!({"name":"p"})], "p")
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
fn a_filter_on_existing_rows_survives_projection() {
    let source = |name: &str| json!({"SourceRef":{"Source":name}});
    let clause = json!({"Condition":{"Exists":{"Expression":source("i")}},"Target":[source("y")]});
    let table = |name: &str, entity: &str| json!({"Name":name,"Entity":entity,"Type":0});
    let query = |clause: &Value| {
        json!({"Version":2,"Where":[clause],
            "From":[table("y","Year"),table("i","Indicators"),table("m","Metrics")]})
    };
    let kept = projected_filters(&query(&clause), None).unwrap();
    assert_eq!(
        kept,
        [json!({"type":"Passthrough","filter":{
            "From":[table("y","Year"),table("i","Indicators")],"Where":[clause]}})]
    );
    let owner = json!({"field":{"Column":{"Expression":{"SourceRef":{"Entity":"Year"}},"Property":"Year"}}});
    assert!(projected_filters(&query(&clause), Some(&owner)).is_none());
    for (path, value) in [
        ("/Target", json!([source("y"), source("m")])),
        ("/Target", json!([source("i")])),
        ("/Target", json!([source("x")])),
        ("/Condition/Exists/Expression", source("x")),
        (
            "/Condition/Exists/Expression",
            json!({"SourceRef":{"Source":"i","Schema":"s"}}),
        ),
    ] {
        let mut changed = clause.clone();
        *changed.pointer_mut(path).unwrap() = value;
        assert!(
            projected_filters(&query(&changed), None).is_none(),
            "{changed}"
        );
    }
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
    let selected = level("s", "Region", false);
    let field = json!({"HierarchyLevel": selected["HierarchyLevel"]});
    let owner = json!({"expression":field});
    let mut by_level = ranking.clone();
    by_level["Where"][0]["Condition"]["In"]["Expressions"][0] = field;
    by_level["From"][0]["Expression"]["Subquery"]["Query"]["Select"][0] = selected;
    let mut expected = result[0].clone();
    expected["pbix_hierarchy"] = json!("Dates");
    assert_eq!(
        projected_filters(&by_level, Some(&owner)),
        Some(vec![expected])
    );
    by_level["From"][0]["Expression"]["Subquery"]["Query"]["Select"][0] =
        level("s", "Other", false);
    assert!(projected_filters(&by_level, Some(&owner)).is_none());
    let categorical = json!({"From":[{"Name":"s","Entity":"Sales"}],"Where":[{"Condition":{"In":{"Expressions":[column],"Values":[[{"Literal":{"Value":"'East'"}}]]}}}]});
    let projected = projected_filters(&categorical, Some(&owner)).unwrap();
    assert_eq!(projected[0]["pbix_hierarchy"], "Dates");
    assert_eq!(
        projected[0]["filter"]["Where"][0]["Condition"]["In"]["Values"][0][0]["Literal"]["Value"],
        "'East'"
    );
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
fn tab_order_uses_the_desktop_layout_and_ignores_invalid_values() {
    let layout = json!({"sections":[{"name":"p","visualContainers":[
        {"config":{"name":"a","layouts":[{"id":1,"position":{"tabOrder":8}},{"id":0,"position":{"tabOrder":-4}}]}},
        {"config":{"name":"b"},"tabOrder":0},
        {"config":{"name":"c"},"tabOrder":"bad"},
        {"config":{"name":"d","layouts":[{"id":0,"position":{"tabOrder":1}}]},"tabOrder":7}
    ]}]});
    let projected =
        report_layout(&json!({"name":"synthetic","layout_json":layout.to_string()})).unwrap();
    let visuals = &projected["children"][0]["children"][0]["children"];
    assert_eq!(visuals[0]["raw_payload"]["tabOrder"], -4);
    assert_eq!(visuals[0]["raw_payload"]["z"], 0);
    assert_eq!(visuals[1]["raw_payload"]["tabOrder"], 0);
    assert!(visuals[2]["raw_payload"].get("tabOrder").is_none());
    assert_eq!(visuals[3]["raw_payload"]["tabOrder"], 1);
    assert_eq!(visuals[3]["raw_payload"]["z"], 7);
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
fn pages_follow_the_saved_ordinal_and_a_missing_one_is_zero() {
    let order = |ordinals: &[Value]| {
        let sections: Vec<Value> = ordinals
            .iter()
            .enumerate()
            .map(|(index, ordinal)| {
                let mut page = json!({"name": format!("p{index}")});
                if !ordinal.is_null() {
                    page["ordinal"] = ordinal.clone();
                }
                page
            })
            .collect();
        let layout = json!({ "sections": sections }).to_string();
        let report = report_layout(&json!({"name": "synthetic", "layout_json": layout})).unwrap();
        let pages = report["children"][0]["children"].as_array().unwrap();
        let ids: Vec<&str> = pages
            .iter()
            .map(|page| page["attributes"]["page_id"].as_str().unwrap())
            .collect();
        ids.join(" ")
    };
    assert_eq!(order(&[json!(1), json!(2), Value::Null]), "p2 p0 p1");
    assert_eq!(order(&[json!(10), json!(9), json!(0)]), "p2 p1 p0");
    assert_eq!(
        order(&[json!(1), json!(0), json!(1), json!(0)]),
        "p1 p3 p0 p2"
    );
    assert_eq!(order(&[Value::Null, Value::Null, Value::Null]), "p0 p1 p2");
}

#[test]
fn hidden_pages_are_named_as_in_pbir() {
    let configs = [
        json!({}),
        json!({"visibility": 0, "type": 2}),
        json!({"visibility": 1}),
        json!({"type": 1}),
        json!({"visibility": 1, "type": 1, "relationships": [{"source": "a", "target": "b", "type": 3}]}),
    ];
    let sections: Vec<Value> = configs
        .iter()
        .enumerate()
        .map(|(index, config)| json!({"name": format!("p{index}"), "config": config.to_string()}))
        .collect();
    let layout = json!({ "sections": sections }).to_string();
    let projected = report_layout(&json!({"name": "synthetic", "layout_json": layout})).unwrap();
    let pages = projected["children"][0]["children"].as_array().unwrap();
    let payloads: Vec<&Value> = pages.iter().map(|page| &page["raw_payload"]).collect();
    assert_eq!(
        json!(payloads),
        json!([
            null,
            null,
            {"visibility": "HiddenInViewMode"},
            null,
            {
                "visualInteractions": [{"source": "a", "target": "b", "type": "NoFilter"}],
                "visibility": "HiddenInViewMode",
            },
        ])
    );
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

#[test]
fn inverted_axes_and_line_types_survive_projection() {
    let literal = |value: &str| json!({"expr": {"Literal": {"Value": value}}});
    let selector = json!({"metadata": "Sum(Sales.Amount)"});
    let objects = json!({
        "valueAxis": [{"properties": {"invertAxis": literal("true")}}],
        "categoryAxis": [{"properties": {"invertAxis": literal("false")}}],
        "lineStyles": [
            {"properties": {"lineChartType": literal("'step'"), "strokeWidth": literal("3L")}},
            {"properties": {"interpolationStep": literal("'after'")}, "selector": selector},
            {"properties": {"showMarker": literal("true")}},
        ],
    });
    let style = |kind: &str| {
        let config = json!({"name": "v", "singleVisual": {"visualType": kind, "objects": objects}});
        let layout = json!({"sections": [{"name": "p", "visualContainers": [{"config": config}]}]});
        let projected =
            report_layout(&json!({"name": "synthetic", "layout_json": layout.to_string()}))
                .unwrap();
        projected["children"][0]["children"][0]["children"][0]["raw_payload"]["pbix_style"].clone()
    };
    assert_eq!(
        style("lineChart"),
        json!({
            "valueAxis.invertAxis": "true",
            "categoryAxis.invertAxis": "false",
            "lineStyles": [
                {"properties": {"lineChartType": literal("'step'")}, "selector": null},
                {"properties": {"interpolationStep": literal("'after'")}, "selector": selector},
            ],
        })
    );
    assert_eq!(style("card"), Value::Null);
}

#[test]
fn page_pictures_are_kept_where_the_report_declares_them() {
    let picture = json!({"image": {"scaling": "'Fit'", "url": {"expr": {"ResourcePackageItem": {
        "PackageName": "RegisteredResources", "PackageType": 1, "ItemName": "sky.png"
    }}}}});
    let page = |objects: Value| page_payload(&json!({"config": {"objects": objects}}));
    assert_eq!(
        page(json!({"background": [{"properties": {"image": picture}}]})),
        json!({"pbix_page_images": {"background": picture}})
    );
    assert_eq!(
        page(
            json!({"outspace": [{"properties": {"image": picture, "transparency": {"expr": {"Literal": {"Value": "0D"}}}}}]})
        ),
        json!({"pbix_outspace": {"transparency": "0D"}, "pbix_page_images": {"outspace": picture}})
    );
    assert_eq!(
        page(json!({"background": [{"properties": {}}]})),
        Value::Null
    );
}

#[test]
fn slicer_buttons_keep_their_action() {
    let report = Report {
        sections: Default::default(),
        pages: &[],
        bookmarks: &Value::Null,
    };
    let literal = |value: &str| json!({"expr": {"Literal": {"Value": value}}});
    for (native, kind) in [
        ("'ClearAllSlicers'", "clear_filters"),
        ("'ApplyAllSlicers'", "apply_filters"),
    ] {
        let link =
            json!({"show": literal("true"), "type": literal(native), "bookmark": literal("'old'")});
        let single = json!({"vcObjects": {"visualLink": [{"properties": link}]}});
        assert_eq!(
            visual_action(&single, &report, "p"),
            Some(json!({"kind": kind, "target_page": null, "fields": [], "reason": null}))
        );
    }
}

#[test]
fn visual_and_page_backgrounds_are_extracted_with_theme_colors() {
    let page_cfg = json!({
        "objects": {
            "background": [{"properties": {
                "color": {"solid": {"color": {"expr": {"Literal": {"Value": "'#222431'"}}}}},
                "transparency": {"expr": {"Literal": {"Value": "0D"}}},
            }}],
            "outspace": [{"properties": {
                "color": {"solid": {"color": {"expr": {"ThemeDataColor": {"ColorId": 0, "Percent": -0.1}}}}},
                "transparency": {"expr": {"Literal": {"Value": "10D"}}},
            }}],
        }
    });
    let btn_cfg = json!({
        "name": "btn",
        "singleVisual": {
            "visualType": "actionButton",
            "vcObjects": {"background": [{"properties": {
                "show": {"expr": {"Literal": {"Value": "false"}}},
                "color": {"solid": {"color": {"expr": {"ThemeDataColor": {"ColorId": 9, "Percent": 0.0}}}}},
                "transparency": {"expr": {"Literal": {"Value": "70D"}}},
            }}]}
        }
    });
    let card_cfg = json!({
        "name": "card",
        "singleVisual": {
            "visualType": "card",
            "vcObjects": {"background": [{"properties": {
                "show": {"expr": {"Literal": {"Value": "true"}}},
                "color": {"solid": {"color": {"expr": {"Literal": {"Value": "'#E6E6E6'"}}}}},
            }}]}
        }
    });
    let layout = json!({
        "sections": [{
            "name": "p",
            "config": page_cfg.to_string(),
            "visualContainers": [
                {"config": btn_cfg.to_string()},
                {"config": card_cfg.to_string()},
            ]
        }]
    });
    let projected =
        report_layout(&json!({"name": "synthetic", "layout_json": layout.to_string()})).unwrap();
    let page = &projected["children"][0]["children"][0];
    assert_eq!(
        page["raw_payload"],
        json!({
            "pbix_background": {"color": "#222431", "transparency": "0D"},
            "pbix_outspace": {"color": {"ColorId": 0, "Percent": -0.1}, "transparency": "10D"},
        })
    );
    let visuals = page["children"].as_array().unwrap();
    assert_eq!(
        visuals[0]["raw_payload"]["pbix_background"],
        json!({"show": "false", "color": {"ColorId": 9, "Percent": 0.0}, "transparency": "70D"})
    );
    assert_eq!(
        visuals[1]["raw_payload"]["pbix_background"],
        json!({"show": "true", "color": "#E6E6E6"})
    );
}

#[test]
fn the_totals_settings_of_tables_and_matrices_survive_projection() {
    let off = json!({"expr": {"Literal": {"Value": "false"}}});
    let style = |kind: &str, objects: Value| {
        let config = json!({"name": "v", "singleVisual": {"visualType": kind, "objects": objects}});
        let layout = json!({"sections": [{"name": "p", "visualContainers": [{"config": config}]}]});
        let projected =
            report_layout(&json!({"name": "synthetic", "layout_json": layout.to_string()}))
                .unwrap();
        projected["children"][0]["children"][0]["children"][0]["raw_payload"]["pbix_style"].clone()
    };
    assert_eq!(
        style(
            "tableEx",
            json!({"total": [{"properties": {"totals": off}}]})
        ),
        json!({"total.totals": "false"})
    );
    assert_eq!(
        style(
            "pivotTable",
            json!({"subTotals": [
                {"properties": {"levelSubtotalEnabled": off}, "selector": {"metadata": "Region"}},
                {"properties": {"columnSubtotals": off}}
            ]})
        ),
        json!({"subTotals.columnSubtotals": "false"})
    );
    let literal = |value: &str| json!({"expr": {"Literal": {"Value": value}}});
    assert_eq!(
        style(
            "pivotTable",
            json!({
                "general": [{"properties": {"layout": literal("'Tabular'")}}],
                "rowHeaders": [{"properties": {"stepped": off}}],
                "subTotals": [{"properties": {
                    "rowSubtotalsPosition": literal("'Top'"),
                    "rowSubtotalsPositionV2": literal("'Bottom'")
                }}]
            })
        ),
        json!({
            "general.layout": "'Tabular'",
            "rowHeaders.stepped": "false",
            "subTotals.rowSubtotalsPosition": "'Top'",
            "subTotals.rowSubtotalsPositionV2": "'Bottom'"
        })
    );
}

#[test]
fn a_level_without_its_total_is_marked_in_its_binding() {
    let source = json!({"SourceRef": {"Source": "s"}});
    let column =
        |name: &str| json!({"Name": name, "Column": {"Expression": source, "Property": name}});
    let query = json!({"From": [{"Name": "s", "Entity": "Sales"}],
        "Select": [column("Region"), column("Month"),
            {"Name": "Profit", "Measure": {"Expression": source, "Property": "Profit"}}]});
    let single = json!({
        "projections": {"Rows": [{"queryRef": "Region"}, {"queryRef": "Month"}], "Values": [{"queryRef": "Profit"}]},
        "objects": {"subTotals": [{"properties": {}}, {
            "properties": {"levelSubtotalEnabled": {"expr": {"Literal": {"Value": "false"}}}},
            "selector": {"metadata": "Region"}
        }]}
    });
    let shape = bindings(&single, &query, None).unwrap();
    let marked: Vec<bool> = shape
        .fields
        .iter()
        .map(|field| field["hides_total"] == true)
        .collect();
    assert_eq!(marked, [true, false, false]);
}

#[cfg(test)]
fn sorted_bookmark(options: Value, page: &str, single: Value) -> Value {
    let state = json!({page: {"visualContainers": {"v": {"singleVisual": single}}}});
    json!({"options": options, "explorationState": {"activeSection": "p", "sections": state}})
}

#[test]
fn a_pbir_button_lowers_the_bookmark_it_links() {
    let literal = |value: &str| json!({"expr": {"Literal": {"Value": value}}});
    let link = json!([{"properties": {
        "show": literal("true"), "type": literal("'Bookmark'"), "bookmark": literal("'Go'")
    }}]);
    let bookmarks = json!([{"name": "Go", "displayName": "Go", "explorationState": {
        "activeSection": "p",
        "sections": {"p": {"visualContainers": {"card": {"singleVisual": {
            "visualType": "card", "objects": {}, "display": {"mode": "hidden"}
        }}}}}
    }}]);
    let button = |objects: &str| {
        json!({"name": "button", "position": {}, "visual": {
            "visualType": "actionButton", "objects": {}, (objects): {"visualLink": link}
        }})
    };
    let card =
        json!({"name": "card", "position": {}, "visual": {"visualType": "card", "objects": {}}});
    for objects in ["visualContainerObjects", "vcObjects"] {
        let document = button(objects);
        let pages = [pbir_layout(&json!({"name": "p"}), &[&document, &card])];
        assert_eq!(
            pbir_action(&document, &bookmarks, &pages, "p"),
            Some(json!({
                "kind": "bookmark", "target_page": "p", "fields": [], "reason": null,
                "visibility": {"shown": [], "hidden": ["card"]}, "resets_data": true
            }))
        );
        assert_eq!(pbir_action(&card, &bookmarks, &pages, "p"), None);
    }
    let mut hidden = button("visualContainerObjects");
    hidden["visual"]["visualContainerObjects"]["visualLink"][0]["properties"]["show"] =
        literal("false");
    let pages = [pbir_layout(&json!({"name": "p"}), &[&hidden])];
    assert_eq!(pbir_action(&hidden, &bookmarks, &pages, "p"), None);
}

#[test]
fn bookmark_carries_the_sort_it_saved() {
    let source = json!({"SourceRef": {"Source": "s"}});
    let region = json!({"Column": {"Expression": source, "Property": "Region"}});
    let mut named = region.clone();
    named["Name"] = json!("Region");
    let mut month = json!({"Column": {"Expression": source, "Property": "Month"}});
    month["Name"] = json!("Month");
    let mut sales = json!({"Measure": {"Expression": source, "Property": "Sales"}});
    sales["Name"] = json!("Sales");
    let prototype = json!({"From": [{"Name": "s", "Entity": "Sales", "Type": 0}],
        "Select": [named, month, sales], "OrderBy": [{"Direction": 1, "Expression": region}]});
    let single = json!({"visualType": "barChart", "prototypeQuery": prototype,
        "projections": {"Category": [{"queryRef": "Region"}], "Y": [{"queryRef": "Sales"}]}});
    let page = json!({"name": "p", "visualContainers": [{"config": {"name": "v", "singleVisual": single},
        "query": {"Commands": [{"SemanticQueryDataShapeCommand": {"Query": prototype}}]}}]});
    let pages = [
        page.clone(),
        json!({"name": "q", "visualContainers": page["visualContainers"]}),
    ];
    let report = Report {
        sections: HashMap::from([
            ("p".to_owned(), section(&pages[0])),
            ("q".to_owned(), section(&pages[1])),
        ]),
        pages: &pages,
        bookmarks: &Value::Null,
    };
    let saved = |direction: u8, expression: &Value| json!({"Direction": direction, "Expression": expression});
    let action = |options: Value, order: Value| {
        bookmark_action(
            Some(&sorted_bookmark(
                options,
                "p",
                json!({"visualType": "barChart", "objects": {}, "orderBy": order}),
            )),
            &report,
            "p",
        )
    };
    let bound = |kind: &str, property: &str| json!({(kind): {"Expression": {"SourceRef": {"Entity": "Sales"}}, "Property": property}});
    let measure = bound("Measure", "Sales");
    for (order, keys) in [
        (
            json!([saved(2, &bound("Column", "Region"))]),
            json!([{"index": 0, "direction": "desc"}]),
        ),
        (
            json!([saved(2, &measure), saved(1, &region), saved(1, &region)]),
            json!([{"index": 1, "direction": "desc"}, {"index": 0, "direction": "asc"}]),
        ),
    ] {
        let found = action(json!({}), order);
        assert!(found["reason"].is_null(), "{found}");
        assert_eq!(found["resets_data"], true);
        assert_eq!(found["saved_sorts"], json!([{"visual": "v", "keys": keys}]));
    }
    let authored = action(json!({}), json!([saved(1, &bound("Column", "Region"))]));
    assert!(
        authored["reason"].is_null() && authored.get("saved_sorts").is_none(),
        "{authored}"
    );
    let quiet = action(
        json!({"suppressData": true}),
        json!([saved(2, &bound("Column", "Region"))]),
    );
    assert!(quiet["reason"].is_null() && quiet.get("saved_sorts").is_none());
    let elsewhere = sorted_bookmark(
        json!({}),
        "q",
        json!({"orderBy": [saved(2, &bound("Column", "Region"))]}),
    );
    assert_eq!(
        bookmark_action(Some(&elsewhere), &report, "p")["reason"],
        DATA_STATE
    );
    let unbound = bound("Column", "Month");
    let gone = bound("Column", "Gone");
    for order in [
        json!([saved(2, &unbound)]),
        json!([saved(2, &gone)]),
        json!([saved(0, &bound("Column", "Region"))]),
        json!([{"Direction": 2, "Expression": {"Arbitrary": {}}}]),
    ] {
        let found = action(json!({}), order);
        assert_eq!(found["reason"], SORT_STATE, "{found}");
        assert!(found.get("saved_sorts").is_none());
    }
}

#[test]
fn the_sort_of_a_bookmark_is_bound_to_the_projected_fields() {
    let source = json!({"SourceRef": {"Source": "s"}});
    let column =
        |name: &str| json!({"Name": name, "Column": {"Expression": source, "Property": name}});
    let query = json!({"From": [{"Name": "s", "Entity": "Sales", "Type": 0}],
        "Select": [column("Region"), column("Amount"), column("Hidden")]});
    let single = json!({"visualType": "tableEx", "prototypeQuery": query,
        "projections": {"Values": [{"queryRef": "Region"}, {"queryRef": "Amount"}]}});
    let layout = json!({"sections": [{"name": "p", "visualContainers": [{
        "config": {"name": "v", "singleVisual": single},
        "query": {"Commands": [{"SemanticQueryDataShapeCommand": {
            "Query": query,
            "Binding": {"Primary": {"Groupings": [{"Projections": [0, 1]}]}}
        }}]}
    }]}]});
    let projected =
        report_layout(&json!({"name": "synthetic", "layout_json": layout.to_string()})).unwrap();
    let visual = &projected["children"][0]["children"][0]["children"][0];
    let page = &layout["sections"][0];
    let authored = authored_visuals(page);
    let (single, container) = authored.get("v").unwrap();
    let fields = authored_fields(single, container).unwrap();
    assert_eq!(json!(fields), visual["raw_payload"]["pbix_bindings"]);
    assert_eq!(fields[0]["role"], "Values");
}

#[test]
fn a_pbir_bookmark_reads_the_sort_and_projections_it_saved() {
    let entity = json!({"SourceRef": {"Entity": "Sales"}});
    let region = json!({"Column": {"Expression": entity, "Property": "Region"}});
    let month = json!({"Column": {"Expression": entity, "Property": "Month"}});
    let sales = json!({"Measure": {"Expression": entity, "Property": "Sales"}});
    let gone = json!({"Measure": {"Expression": entity, "Property": "Gone"}});
    let chart = json!({"name": "v", "position": {}, "visual": {"visualType": "barChart",
        "query": {"queryState": {
            "Category": {"projections": [{"field": region, "queryRef": "Sales.Region"},
                {"field": month, "queryRef": "Sales.Month", "active": false}]},
            "Y": {"projections": [{"field": sales, "queryRef": "Sales.Sales"}]}},
            "sortDefinition": {"sort": [{"field": region, "direction": "Ascending"}]}}}});
    let pages = [pbir_layout(&json!({"name": "p", "type": 0}), &[&chart])];
    let report = pbir_report(&pages, &Value::Null);
    let saved = |direction: u8, expression: &Value| json!({"Direction": direction, "Expression": expression});
    let action = |single: Value| {
        bookmark_action(Some(&sorted_bookmark(json!({}), "p", single)), &report, "p")
    };
    let kept = action(json!({"visualType": "barChart", "objects": {},
        "activeProjections": {"Category": [region]}, "orderBy": [saved(1, &region)]}));
    assert!(
        kept["reason"].is_null() && kept.get("saved_sorts").is_none(),
        "{kept}"
    );
    let sorted =
        action(json!({"visualType": "barChart", "objects": {}, "orderBy": [saved(2, &sales)]}));
    assert_eq!(
        sorted["saved_sorts"],
        json!([{"visual": "v", "keys": [{"index": 2, "direction": "desc"}]}])
    );
    let changed = action(json!({"visualType": "barChart", "objects": {},
        "activeProjections": {"Category": [month]}}));
    assert_eq!(changed["reason"], DATA_STATE);
    let found =
        action(json!({"visualType": "barChart", "objects": {}, "orderBy": [saved(2, &gone)]}));
    assert_eq!(found["reason"], SORT_STATE);
}
