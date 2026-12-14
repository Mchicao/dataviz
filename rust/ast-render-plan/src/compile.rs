use crate::py::{self, EMPTY, EMPTY_LIST, EMPTY_MAP, Int, Py, as_list, fold, lower, strip, upper};
use crate::text::{self, display_title, logical};
use crate::{PROTOCOL, Result, format};
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};

const MAX_ITEMS: usize = 4096;
const MAX_WORK: usize = 250_000;
const MAX_ORDINAL: i128 = 3_652_059;
const VIRTUAL: [&str; 7] = [
    "Forecast Indicator",
    "Geometry (generated)",
    "Latitude (generated)",
    "Longitude (generated)",
    "Measure Names",
    "Measure Values",
    "Multiple Values",
];
const BINDING_SOURCES: [(&str, &str); 5] = [
    ("columns", "x_axis"),
    ("rows", "y_axis"),
    ("measures", "value"),
    ("measure_columns", "series"),
    ("measure_rows", "value"),
];
const PREDICATE_OPS: [&str; 15] = [
    "eq",
    "ne",
    "gt",
    "gte",
    "lt",
    "lte",
    "in",
    "not_in",
    "between",
    "contains",
    "not_contains",
    "starts_with",
    "not_starts_with",
    "ends_with",
    "not_ends_with",
];
const QUANTITATIVE: [&str; 5] = [":qk", "sum:", "avg:", "min:", "max:"];
const LIMITS: [&str; 3] = [
    "Tableau formula execution does not occur in the RenderPlan.",
    "Manual or unsupported capabilities require a downstream adapter.",
    "The plan carries no row data nor executable connections.",
];

type Roles = Vec<(String, String)>;
type Lookup = HashMap<String, String>;
type DrillPath = (String, String, Vec<String>);

fn encoding_role(channel: &str) -> &'static str {
    match channel {
        "color" => "color",
        "geometry" => "shape",
        "label" | "text" => "label",
        "path" => "series",
        "size" => "size",
        _ => "detail",
    }
}

fn mark_kind(mark: &str) -> Option<&'static str> {
    Some(match mark {
        "bar" => "bar",
        "column" => "column",
        "line" => "line",
        "area" => "area",
        "pie" => "pie",
        "donut" => "donut",
        "scatter" => "scatter",
        "heatmap" => "heatmap",
        "map" | "multipolygon" => "map",
        "textbox" | "text" => "text_box",
        _ => return None,
    })
}

fn intent(kind: &str) -> &'static str {
    match kind {
        "bar" => "bar",
        "column" => "column",
        "line" => "line",
        "area" => "area",
        "pie" => "pie",
        "donut" => "donut",
        "scatter" => "scatter",
        "heatmap" => "heatmap",
        "treemap" => "treemap",
        "map" => "map",
        "kpi" | "card" => "kpi_card",
        "table" => "table",
        "matrix" => "pivot_matrix",
        "text_box" => "text_box",
        "slicer" => "slicer_filter",
        _ => "custom_visual",
    }
}

fn field_role(family: &str) -> Option<&'static str> {
    Some(match family {
        "x_axis" => "x_axis",
        "y_axis" => "y_axis",
        "value" => "value",
        "series" => "series",
        "color" => "color",
        "size" => "size",
        "label" => "label",
        "filter_target" => "filter_target",
        "tooltip" => "tooltip",
        "row" => "row",
        "column" => "column",
        _ => return None,
    })
}

fn object<'a>(value: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>> {
    let object = value.as_object().ok_or("object required")?;
    if object.len() != keys.len() || keys.iter().any(|key| !object.contains_key(*key)) {
        return Err("closed shape".into());
    }
    Ok(object)
}

fn string(value: &Value, key: &str) -> Result<String> {
    Ok(value[key].as_str().ok_or("string required")?.to_owned())
}

fn items<'a>(value: &'a Value, key: &str) -> Result<&'a [Value]> {
    let items = value[key].as_array().ok_or("array required")?;
    if items.len() > MAX_ITEMS {
        return Err("collection bound".into());
    }
    Ok(items)
}

fn flag(value: &Value, key: &str) -> Result<bool> {
    value[key]
        .as_bool()
        .ok_or_else(|| "boolean required".into())
}

fn attributes(value: &Value) -> Result<Py> {
    let decoded = Py::decode(&value["attributes"], 0)?;
    if decoded.is_map() {
        Ok(decoded)
    } else {
        Err("attribute mapping required".into())
    }
}

fn strings(value: &Value, key: &str) -> Result<Vec<String>> {
    items(value, key)?
        .iter()
        .map(|item| Ok(item.as_str().ok_or("string item required")?.to_owned()))
        .collect()
}

fn expression_shape(value: &Value, depth: usize) -> Result<()> {
    if depth > 24 {
        return Err("expression depth".into());
    }
    object(
        value,
        &[
            "kind",
            "value",
            "data_type",
            "name",
            "entity",
            "op",
            "distinct",
            "children",
        ],
    )?;
    for key in ["kind", "data_type", "name", "entity", "op"] {
        string(value, key)?;
    }
    flag(value, "distinct")?;
    Py::decode(&value["value"], 0)?;
    for child in items(value, "children")? {
        expression_shape(child, depth + 1)?;
    }
    Ok(())
}

fn expression(kind: &str, name: &str, entity: &str) -> Value {
    json!({
        "kind": kind,
        "value": ["null", null],
        "data_type": "unknown",
        "name": name,
        "entity": entity,
        "op": "",
        "distinct": false,
        "children": [],
    })
}

fn number(value: f64) -> Result<Value> {
    serde_json::Number::from_f64(value)
        .map(Value::Number)
        .ok_or_else(|| "nonfinite number".into())
}

struct Zone {
    name: Py,
    attrs: Py,
}

struct Dashboard {
    name: String,
    attrs: Py,
    zones: Vec<Zone>,
}

struct Worksheet {
    name: String,
    attrs: Py,
    mark: String,
    forecast: Option<Py>,
    filters: Vec<usize>,
}

struct SourceField {
    name: String,
    attrs: Py,
    unnamed: Option<Py>,
}

struct Datasource {
    name: String,
    attrs: Py,
    fields: Vec<SourceField>,
}

struct Calculation {
    name: String,
    attrs: Py,
    unsupported: Option<Option<String>>,
}

struct Parameter {
    name: String,
    attrs: Py,
    secured: bool,
}

enum TopN {
    Absent,
    Failed,
    Clause {
        expression: Value,
        direction: String,
        limit: String,
    },
}

struct SourceFilter {
    name: String,
    attrs: Py,
    top_n: TopN,
}

struct Action {
    name: String,
    attrs: Py,
}

struct Source {
    schema_version: String,
    origin_kind: String,
    artifact_path: String,
    artifact_hash: String,
    semantic_schema_version: String,
}

struct Request {
    origin: String,
    today: i128,
    source: Source,
    metrics: HashMap<String, String>,
    entities: HashMap<String, String>,
    empty_set_parameters: HashSet<String>,
    empty_set_calculations: HashSet<String>,
    dashboards: Vec<Dashboard>,
    worksheets: Vec<Worksheet>,
    datasources: Vec<Datasource>,
    calculations: Vec<Calculation>,
    parameters: Vec<Parameter>,
    filters: Vec<SourceFilter>,
    actions: Vec<Action>,
}

impl Request {
    fn parse(value: &Value) -> Result<Request> {
        object(
            value,
            &[
                "protocol",
                "origin",
                "today",
                "source",
                "model",
                "dashboards",
                "worksheets",
                "datasources",
                "calculations",
                "parameters",
                "filters",
                "actions",
            ],
        )?;
        if value["protocol"] != PROTOCOL {
            return Err("protocol".into());
        }
        let today = i128::from(value["today"].as_u64().ok_or("today ordinal")?);
        if !(1..=MAX_ORDINAL).contains(&today) {
            return Err("today ordinal range".into());
        }
        let source = &value["source"];
        object(
            source,
            &[
                "schema_version",
                "origin_kind",
                "artifact_path",
                "artifact_hash",
                "semantic_schema_version",
            ],
        )?;
        let model = &value["model"];
        object(model, &["metrics", "parameters", "fields"])?;
        let mut metrics = HashMap::new();
        let mut entities = HashMap::new();
        for metric in items(model, "metrics")? {
            object(metric, &["name", "aggregation", "entity"])?;
            metrics.insert(string(metric, "name")?, string(metric, "aggregation")?);
            entities.insert(string(metric, "name")?, string(metric, "entity")?);
        }
        let mut empty_set_parameters = HashSet::new();
        for parameter in items(model, "parameters")? {
            object(parameter, &["name", "is_set", "default"])?;
            let default = string(parameter, "default")?;
            if !["none", "empty", "filled"].contains(&default.as_str()) {
                return Err("parameter default state".into());
            }
            if flag(parameter, "is_set")? && default == "empty" {
                empty_set_parameters.insert(string(parameter, "name")?);
            }
        }
        let mut empty_set_calculations = HashSet::new();
        for field in items(model, "fields")? {
            object(field, &["name", "sets"])?;
            let name = string(field, "name")?;
            if strings(field, "sets")?
                .iter()
                .any(|set| empty_set_parameters.contains(set))
            {
                empty_set_calculations.insert(name);
            }
        }
        let filters = items(value, "filters")?
            .iter()
            .map(|item| {
                object(item, &["name", "attributes", "top_n"])?;
                let top_n = match &item["top_n"] {
                    Value::Null => TopN::Absent,
                    Value::String(marker) if marker == "error" => TopN::Failed,
                    clause => {
                        object(clause, &["expression", "direction", "limit"])?;
                        expression_shape(&clause["expression"], 0)?;
                        let direction = string(clause, "direction")?;
                        let limit = string(clause, "limit")?;
                        if !["asc", "desc"].contains(&direction.as_str())
                            || limit.is_empty()
                            || limit.len() > 1300
                            || limit.starts_with('0')
                            || !limit.bytes().all(|byte| byte.is_ascii_digit())
                        {
                            return Err("top-n clause".into());
                        }
                        TopN::Clause {
                            expression: clause["expression"].clone(),
                            direction,
                            limit,
                        }
                    }
                };
                Ok(SourceFilter {
                    name: string(item, "name")?,
                    attrs: attributes(item)?,
                    top_n,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let worksheets = items(value, "worksheets")?
            .iter()
            .map(|item| {
                object(item, &["name", "attributes", "mark", "forecast", "filters"])?;
                let forecast = if item["forecast"].is_null() {
                    None
                } else {
                    let decoded = Py::decode(&item["forecast"], 0)?;
                    if !decoded.is_map() {
                        return Err("forecast mapping".into());
                    }
                    Some(decoded)
                };
                let indices = items(item, "filters")?
                    .iter()
                    .map(|index| {
                        let index = usize::try_from(index.as_u64().ok_or("filter index")?)?;
                        if index >= filters.len() {
                            return Err("filter index range".into());
                        }
                        Ok(index)
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(Worksheet {
                    name: string(item, "name")?,
                    attrs: attributes(item)?,
                    mark: string(item, "mark")?,
                    forecast,
                    filters: indices,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let dashboards = items(value, "dashboards")?
            .iter()
            .map(|item| {
                object(item, &["name", "attributes", "zones"])?;
                let zones = items(item, "zones")?
                    .iter()
                    .map(|zone| {
                        object(zone, &["name", "attributes"])?;
                        Ok(Zone {
                            name: Py::Str(string(zone, "name")?),
                            attrs: attributes(zone)?,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(Dashboard {
                    name: string(item, "name")?,
                    attrs: attributes(item)?,
                    zones,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let datasources = items(value, "datasources")?
            .iter()
            .map(|item| {
                object(item, &["name", "attributes", "fields"])?;
                let fields = items(item, "fields")?
                    .iter()
                    .map(|field| {
                        object(field, &["name", "attributes", "unnamed"])?;
                        let unnamed = items(field, "unnamed")?;
                        if unnamed.len() > 1 {
                            return Err("unnamed bound".into());
                        }
                        Ok(SourceField {
                            name: string(field, "name")?,
                            attrs: attributes(field)?,
                            unnamed: unnamed
                                .first()
                                .map(|value| Py::decode(value, 0))
                                .transpose()?,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Ok(Datasource {
                    name: string(item, "name")?,
                    attrs: attributes(item)?,
                    fields,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let calculations = items(value, "calculations")?
            .iter()
            .map(|item| {
                object(item, &["name", "attributes", "grouped", "classification"])?;
                let grouped = flag(item, "grouped")?;
                let classification = &item["classification"];
                let unsupported = if grouped {
                    if !classification.is_null() {
                        return Err("grouped classification".into());
                    }
                    None
                } else {
                    object(classification, &["supported", "reason"])?;
                    let reason = string(classification, "reason")?;
                    Some((!flag(classification, "supported")?).then_some(reason))
                };
                Ok(Calculation {
                    name: string(item, "name")?,
                    attrs: attributes(item)?,
                    unsupported,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let parameters = items(value, "parameters")?
            .iter()
            .map(|item| {
                object(item, &["name", "attributes", "secured"])?;
                Ok(Parameter {
                    name: string(item, "name")?,
                    attrs: attributes(item)?,
                    secured: flag(item, "secured")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let actions = items(value, "actions")?
            .iter()
            .map(|item| {
                object(item, &["name", "attributes"])?;
                Ok(Action {
                    name: string(item, "name")?,
                    attrs: attributes(item)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Request {
            origin: string(value, "origin")?,
            today,
            source: Source {
                schema_version: string(source, "schema_version")?,
                origin_kind: string(source, "origin_kind")?,
                artifact_path: string(source, "artifact_path")?,
                artifact_hash: string(source, "artifact_hash")?,
                semantic_schema_version: string(source, "semantic_schema_version")?,
            },
            metrics,
            entities,
            empty_set_parameters,
            empty_set_calculations,
            dashboards,
            worksheets,
            datasources,
            calculations,
            parameters,
            filters,
            actions,
        })
    }
}

fn days_before_year(year: i128) -> i128 {
    let previous = year - 1;
    previous * 365 + previous / 4 - previous / 100 + previous / 400
}

fn leap(year: i128) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_before_month(year: i128, month: i128) -> i128 {
    const BEFORE: [i128; 13] = [0, 0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    BEFORE[month as usize] + i128::from(month > 2 && leap(year))
}

fn to_ordinal(year: i128, month: i128, day: i128) -> Result<i128> {
    if !(1..=9999).contains(&year) {
        return Err("date year range".into());
    }
    Ok(days_before_year(year) + days_before_month(year, month) + day)
}

fn from_ordinal(ordinal: i128) -> Result<(i128, i128, i128)> {
    if !(1..=MAX_ORDINAL).contains(&ordinal) {
        return Err("date ordinal range".into());
    }
    let mut year = 1;
    while days_before_year(year + 1) < ordinal {
        year += 400.min(((ordinal - days_before_year(year + 1)) / 366).max(1));
    }
    while days_before_year(year) >= ordinal {
        year -= 1;
    }
    let mut month = 12;
    while days_before_year(year) + days_before_month(year, month) >= ordinal {
        month -= 1;
    }
    let day = ordinal - days_before_year(year) - days_before_month(year, month);
    Ok((year, month, day))
}

fn shift_month(ordinal: i128, months: i128) -> Result<i128> {
    let (year, month, _) = from_ordinal(ordinal)?;
    let index = year
        .checked_mul(12)
        .and_then(|value| value.checked_add(month - 1))
        .and_then(|value| value.checked_add(months))
        .ok_or("month overflow")?;
    to_ordinal(index.div_euclid(12), index.rem_euclid(12) + 1, 1)
}

fn shift_period(ordinal: i128, period: &str, count: i128) -> Result<i128> {
    let shifted = match period {
        "day" => ordinal.checked_add(count),
        "week" => count
            .checked_mul(7)
            .and_then(|days| ordinal.checked_add(days)),
        "month" => return shift_month(ordinal, count),
        "quarter" => return shift_month(ordinal, count.checked_mul(3).ok_or("quarter overflow")?),
        _ => {
            let (year, _, _) = from_ordinal(ordinal)?;
            return to_ordinal(year.checked_add(count).ok_or("year overflow")?, 1, 1);
        }
    }
    .ok_or("day overflow")?;
    from_ordinal(shifted).map(|_| shifted)
}

fn iso(ordinal: i128) -> Result<String> {
    let (year, month, day) = from_ordinal(ordinal)?;
    Ok(format!("{year:04}-{month:02}-{day:02}"))
}

#[derive(Clone)]
struct Geometry {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    z: i64,
    floating: bool,
    hidden: bool,
    full: bool,
}

impl Geometry {
    fn mode_only() -> Geometry {
        Geometry {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            z: 0,
            floating: false,
            hidden: false,
            full: false,
        }
    }

    fn mode(&self) -> &'static str {
        if self.floating { "floating" } else { "tiled" }
    }

    fn spec(&self) -> Result<Value> {
        if !self.full {
            return Ok(json!({"layout_mode": "tiled"}));
        }
        let mut spec = self.presentation()?;
        if self.hidden {
            spec["visibility"] = json!("hidden");
        }
        Ok(spec)
    }

    fn presentation(&self) -> Result<Value> {
        Ok(json!({
            "x": number(self.x)?,
            "y": number(self.y)?,
            "width": number(self.width)?,
            "height": number(self.height)?,
            "z_index": self.z,
            "layout_mode": self.mode(),
        }))
    }
}

struct Predicate {
    op: String,
    field: String,
    values: Vec<Value>,
}

type Projections = HashMap<String, (String, Option<&'static str>)>;

#[derive(Default)]
struct Bindings {
    roles: Roles,
    projections: Projections,
}

impl Bindings {
    fn bind(
        &mut self,
        role: &str,
        field: &str,
        mut reference: String,
        forecast: bool,
    ) -> Result<()> {
        let raw = field
            .rsplit("].[")
            .next()
            .unwrap_or(field)
            .trim_matches(['[', ']']);
        let operation = match raw.split_once(':').map(|(op, _)| lower(op)).as_deref() {
            Some("avg") if text::bare_field(raw).is_some() => Some("avg"),
            Some("cnt" | "count") if text::bare_field(raw).is_some() => Some("count"),
            Some("cntd") if text::bare_field(raw).is_some() => Some("count_distinct"),
            Some("yr")
                if text::bare_field(raw).is_some()
                    && (!forecast
                        || self
                            .roles
                            .iter()
                            .any(|(_, r)| r.starts_with("field:") && r != &reference)) =>
            {
                Some("year")
            }
            _ => None,
        };
        let name = reference.split_once(':').map_or("", |(_, name)| name);
        let projection = (name.to_owned(), operation);
        if self
            .projections
            .get(&reference)
            .is_some_and(|p| *p != projection)
        {
            reference = format!("{reference}__{}", operation.unwrap_or("value"));
            if self
                .projections
                .get(&reference)
                .is_some_and(|p| *p != projection)
            {
                return Err("binding aliases collide".into());
            }
        }
        self.projections.insert(reference.clone(), projection);
        add_role(&mut self.roles, role, reference);
        Ok(())
    }
}

struct Query {
    datasource: String,
    select: Vec<Value>,
    filters: Vec<Predicate>,
    group_by: Vec<Value>,
    sort_by: Vec<(Value, String)>,
    limit: Option<String>,
}

impl Query {
    fn control(datasource: &str, name: &str) -> Query {
        Query {
            datasource: datasource.to_owned(),
            select: vec![
                json!({"expression": expression("field_ref", name, ""), "alias": name, "aggregation": null}),
            ],
            filters: Vec::new(),
            group_by: vec![expression("field_ref", name, "")],
            sort_by: Vec::new(),
            limit: None,
        }
    }

    fn spec(&self) -> Value {
        json!({
            "from_datasource": self.datasource,
            "select": self.select,
            "filters": self.filters.iter().map(|predicate| json!({
                "op": predicate.op,
                "expression": expression("field_ref", &predicate.field, ""),
                "values": predicate.values,
            })).collect::<Vec<_>>(),
            "group_by": self.group_by,
            "sort_by": self.sort_by.iter().map(|(expression, direction)| json!({
                "expression": expression,
                "direction": direction,
            })).collect::<Vec<_>>(),
            "limit": self.limit,
        })
    }
}

struct Visual {
    name: String,
    kind: String,
    page: String,
    title: String,
    roles: Roles,
    geometry: Geometry,
    query: Option<Query>,
    forecast: Option<Value>,
    liveness: &'static str,
    format: Option<String>,
}

impl Visual {
    fn spec(&self) -> Result<Value> {
        let mut roles = Map::new();
        for (role, reference) in &self.roles {
            roles.insert(role.clone(), json!(reference));
        }
        Ok(json!({
            "name": self.name,
            "kind": self.kind,
            "page": self.page,
            "title": self.title,
            "data_roles": roles,
            "geometry": self.geometry.spec()?,
            "query": self.query.as_ref().map(Query::spec),
            "forecast": self.forecast,
            "liveness_policy": self.liveness,
            "format_string": self.format,
        }))
    }
}

struct Rule {
    id: String,
    source: String,
    targets: Vec<String>,
    behavior: &'static str,
}

struct Capability {
    kind: &'static str,
    name: String,
    status: &'static str,
    reason: String,
    index: usize,
}

#[derive(Default)]
struct Output {
    visuals: Vec<Visual>,
    interactions: Vec<Value>,
    presentation_pages: Vec<Value>,
    interaction_pages: Vec<Value>,
}

fn add_role(roles: &mut Roles, role: &str, value: String) {
    if value.is_empty() {
        return;
    }
    let prefix = format!("{role}_");
    if roles
        .iter()
        .any(|(key, existing)| *existing == value && (key == role || key.starts_with(&prefix)))
    {
        return;
    }
    let mut key = role.to_owned();
    let mut index = 1;
    while roles.iter().any(|(existing, _)| *existing == key) {
        index += 1;
        key = format!("{role}_{index}");
    }
    roles.push((key, value));
}

fn set_role(roles: &mut Roles, role: &str, value: &str) {
    if let Some(entry) = roles.iter_mut().find(|(key, _)| key == role) {
        entry.1 = value.to_owned();
    } else {
        roles.push((role.to_owned(), value.to_owned()));
    }
}

fn role_family(role: &str) -> &str {
    match role.rsplit_once('_') {
        Some((head, digits))
            if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            head
        }
        _ => role,
    }
}

fn axis_role(role: &str) -> Option<(bool, u64)> {
    let (vertical, rest) = if let Some(rest) = role.strip_prefix("x_axis") {
        (false, rest)
    } else {
        (true, role.strip_prefix("y_axis")?)
    };
    if rest.is_empty() {
        return Some((vertical, 0));
    }
    let digits = rest.strip_prefix('_')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((vertical, digits.parse().ok()?))
}

fn axis_levels(visual: &Visual) -> Vec<String> {
    let mut horizontal = Vec::new();
    let mut vertical = Vec::new();
    for (role, reference) in &visual.roles {
        let Some((is_vertical, index)) = axis_role(role) else {
            continue;
        };
        let Some(field) = reference.strip_prefix("field:") else {
            continue;
        };
        if is_vertical {
            vertical.push((index, field.to_owned()));
        } else {
            horizontal.push((index, field.to_owned()));
        }
    }
    let mut chosen = if vertical.len() >= horizontal.len() {
        vertical
    } else {
        horizontal
    };
    if chosen.len() < 2 {
        return Vec::new();
    }
    chosen.sort();
    let mut ordered: Vec<String> = Vec::new();
    for (_, field) in chosen {
        if !ordered.contains(&field) {
            ordered.push(field);
        }
    }
    if ordered.len() >= 2 {
        ordered
    } else {
        Vec::new()
    }
}

fn belongs(levels: &[String], declared: &[String]) -> bool {
    let mut cursor = 0;
    for level in levels {
        match declared[cursor.min(declared.len())..]
            .iter()
            .position(|item| item == level)
        {
            Some(offset) => cursor += offset + 1,
            None => return false,
        }
    }
    true
}

fn lookup_field(lookup: Option<&Lookup>, raw: &str) -> String {
    lookup
        .and_then(|lookup| lookup.get(raw).or_else(|| lookup.get(&logical(raw))))
        .cloned()
        .unwrap_or_else(|| raw.to_owned())
}

fn unique(candidates: HashMap<String, HashSet<String>>) -> HashMap<String, String> {
    candidates
        .into_iter()
        .filter_map(|(key, values)| {
            (values.len() == 1)
                .then(|| values.into_iter().next())
                .flatten()
                .map(|value| (key, value))
        })
        .collect()
}

fn insert_unique(target: &mut HashMap<String, HashSet<String>>, key: &str, value: &str) {
    target
        .entry(key.to_owned())
        .or_default()
        .insert(value.to_owned());
}

struct Lookups {
    field_names: Vec<(String, Lookup)>,
    field_display: HashMap<String, Lookup>,
    parameter_names: Lookup,
    parameter_display: Lookup,
    parameter_values: Lookup,
}

impl Lookups {
    fn build(request: &Request) -> Result<Lookups> {
        let mut field_names: Vec<(String, Lookup)> = Vec::new();
        let mut field_display = HashMap::new();
        for datasource in &request.datasources {
            let mut internal_names = HashSet::new();
            let mut caption_candidates = HashMap::new();
            let mut captions_by_name = HashMap::new();
            for field in &datasource.fields {
                let internal = logical(&field.name);
                internal_names.insert(internal.clone());
                let unnamed = match &field.unnamed {
                    Some(value) => strip(&value.text()?).to_owned(),
                    None => String::new(),
                };
                let mut caption = strip(&field.attrs.attr("caption").or(&EMPTY).text()?).to_owned();
                if !unnamed.is_empty() && text::function_caption(&caption) {
                    caption = unnamed.clone();
                }
                let display = if caption.is_empty() { unnamed } else { caption };
                if !display.is_empty() {
                    insert_unique(&mut caption_candidates, &display, &internal);
                    insert_unique(&mut captions_by_name, &internal, &display);
                }
            }
            let mut lookup: Lookup = internal_names
                .iter()
                .map(|name| (name.clone(), name.clone()))
                .collect();
            for (caption, internal) in unique(caption_candidates) {
                if !internal_names.contains(&caption) {
                    lookup.insert(caption, internal);
                }
            }
            if let Some(entry) = field_names
                .iter_mut()
                .find(|(name, _)| *name == datasource.name)
            {
                entry.1 = lookup;
            } else {
                field_names.push((datasource.name.clone(), lookup));
            }
            field_display.insert(datasource.name.clone(), unique(captions_by_name));
        }
        let internal_names: HashSet<String> = request
            .parameters
            .iter()
            .map(|parameter| logical(&parameter.name))
            .collect();
        let mut aliases = HashMap::new();
        let mut captions_by_name = HashMap::new();
        let mut values = HashMap::new();
        for parameter in &request.parameters {
            let internal = logical(&parameter.name);
            let caption = strip(&parameter.attrs.attr("caption").or(&EMPTY).text()?).to_owned();
            if !caption.is_empty() {
                insert_unique(&mut aliases, &caption, &internal);
                insert_unique(&mut captions_by_name, &internal, &caption);
            }
        }
        for parameter in &request.parameters {
            let name = logical(&parameter.name);
            let alias = strip(&parameter.attrs.attr("alias").or(&EMPTY).text()?).to_owned();
            let value = if alias.is_empty() {
                strip(&parameter.attrs.attr("value").or(&EMPTY).text()?).to_owned()
            } else {
                alias
            };
            if !value.is_empty() {
                insert_unique(&mut values, &name, &value);
            }
        }
        let mut parameter_names: Lookup = internal_names
            .iter()
            .map(|name| (name.clone(), name.clone()))
            .collect();
        for (caption, internal) in unique(aliases) {
            if !internal_names.contains(&caption) {
                parameter_names.insert(caption, internal);
            }
        }
        Ok(Lookups {
            field_names,
            field_display,
            parameter_names,
            parameter_display: unique(captions_by_name),
            parameter_values: unique(values),
        })
    }

    fn fields(&self, datasource: &str) -> Option<&Lookup> {
        self.field_names
            .iter()
            .find(|(name, _)| name == datasource)
            .map(|(_, lookup)| lookup)
    }
}

const FORMAT_KINDS: [&str; 22] = [
    "area",
    "bar",
    "card",
    "column",
    "combo",
    "decomposition_tree",
    "donut",
    "kpi",
    "line",
    "lollipop",
    "matrix",
    "percent_stacked_bar",
    "percent_stacked_column",
    "pie",
    "ribbon",
    "scatter",
    "stacked_area",
    "stacked_bar",
    "stacked_column",
    "table",
    "treemap",
    "waterfall",
];

fn field_formats(request: &Request) -> HashMap<String, HashMap<String, Option<String>>> {
    let mut result = HashMap::new();
    for datasource in &request.datasources {
        let entity = datasource.name.trim_matches(['[', ']']);
        let mut formats: HashMap<String, Option<String>> = HashMap::new();
        for field in &datasource.fields {
            let name = logical(&field.name);
            let translated = match field.attrs.attr("default-format") {
                Py::Str(raw) => format::tableau(raw),
                _ => None,
            };
            let qualified = format!("{}.{name}", datasource.name);
            let measure = if !datasource.name.is_empty() && request.metrics.contains_key(&qualified)
            {
                Some(qualified)
            } else {
                request.metrics.contains_key(&name).then(|| name.clone())
            };
            let mut keys = vec![format!("field:{name}")];
            if let Some(measure) = measure
                && request
                    .entities
                    .get(&measure)
                    .is_some_and(|owner| owner == entity)
            {
                keys.push(format!("measure:{measure}"));
            }
            for key in keys {
                let value = match formats.get(&key) {
                    Some(existing) if *existing != translated => None,
                    _ => translated.clone(),
                };
                formats.insert(key, value);
            }
        }
        result.insert(datasource.name.clone(), formats);
    }
    result
}

struct Compiler<'a> {
    request: &'a Request,
    lookups: Lookups,
    formats: HashMap<String, HashMap<String, Option<String>>>,
    by_name: HashMap<&'a str, usize>,
    parameter_names: HashSet<String>,
    default_datasource: Option<String>,
    work: Cell<usize>,
}

impl<'a> Compiler<'a> {
    fn new(request: &'a Request) -> Result<Compiler<'a>> {
        let mut by_name = HashMap::new();
        for (index, worksheet) in request.worksheets.iter().enumerate() {
            by_name.insert(worksheet.name.as_str(), index);
        }
        let datasources: Vec<&String> = request
            .datasources
            .iter()
            .map(|datasource| &datasource.name)
            .filter(|name| *name != "Parameters")
            .collect();
        Ok(Compiler {
            request,
            lookups: Lookups::build(request)?,
            formats: field_formats(request),
            by_name,
            parameter_names: request
                .parameters
                .iter()
                .map(|parameter| parameter.name.trim_matches(['[', ']']).to_owned())
                .collect(),
            default_datasource: (datasources.len() == 1).then(|| datasources[0].clone()),
            work: Cell::new(0),
        })
    }

    fn spend(&self, amount: usize) -> Result<()> {
        let total = self.work.get().saturating_add(amount);
        if total > MAX_WORK {
            return Err("work budget".into());
        }
        self.work.set(total);
        Ok(())
    }

    fn resolve_measure(&self, clean: &str, datasource: Option<&str>) -> Option<String> {
        if let Some(ds) = datasource.filter(|ds| !ds.is_empty()) {
            let qualified = format!("{ds}.{clean}");
            if self.request.metrics.contains_key(&qualified) {
                return Some(qualified);
            }
        }
        if self.request.metrics.contains_key(clean) {
            return Some(clean.to_owned());
        }
        None
    }

    fn worksheet_datasource(&self, attrs: &Py) -> Result<Option<String>> {
        let datasources: Vec<String> = as_list(attrs.attr("datasources"))?
            .into_iter()
            .filter(|name| name != "Parameters")
            .collect();
        Ok(if datasources.len() == 1 {
            Some(datasources[0].clone())
        } else {
            self.default_datasource.clone()
        })
    }

    fn visual_format(
        &self,
        kind: &str,
        roles: &Roles,
        projections: &Projections,
        datasource: Option<&str>,
    ) -> Option<String> {
        if !FORMAT_KINDS.contains(&kind) {
            return None;
        }
        let formats = self.formats.get(datasource.unwrap_or(""));
        let mut found = HashSet::new();
        let mut quantities = HashSet::new();
        let mut formatted = HashSet::new();
        for (role, reference) in roles {
            let family = role_family(role);
            if field_role(family).is_none() && !(kind == "table" && family == "detail") {
                continue;
            }
            let (prefix, name) = reference
                .split_once(':')
                .unwrap_or((reference.as_str(), ""));
            let (source, operation) = projections
                .get(reference)
                .map_or((name, None), |(source, operation)| {
                    (source.as_str(), *operation)
                });
            let aggregation = operation.unwrap_or("");
            let counted = matches!(aggregation, "count" | "count_distinct")
                || (aggregation.is_empty()
                    && prefix == "measure"
                    && self.request.metrics.get(source).is_some_and(|metric| {
                        matches!(metric.as_str(), "count" | "count_distinct")
                    }));
            if !counted
                && !matches!(aggregation, "sum" | "avg" | "min" | "max" | "median")
                && (!aggregation.is_empty() || prefix != "measure")
            {
                continue;
            }
            let key = format!("{prefix}:{source}");
            if !counted && let Some(Some(pattern)) = formats.and_then(|formats| formats.get(&key)) {
                found.insert(pattern.as_str());
                formatted.insert((key.clone(), aggregation));
            }
            quantities.insert((key, aggregation));
        }
        if found.len() != 1 || quantities != formatted {
            return None;
        }
        found.into_iter().next().map(str::to_owned)
    }

    fn neutral_ref(&self, clean: &str, datasource: Option<&str>) -> String {
        if let Some(resolved) = self.resolve_measure(clean, datasource) {
            format!("measure:{resolved}")
        } else if self.parameter_names.contains(clean) {
            format!("parameter:{clean}")
        } else {
            format!("field:{clean}")
        }
    }

    fn relative_bounds(&self, attrs: &Py) -> Result<Option<(String, String)>> {
        let spec = attrs.attr("relative_date");
        if !spec.is_map() {
            return Ok(None);
        }
        let period = lower(&spec.attr("period").or(&EMPTY).text()?);
        let today = self.request.today;
        let start = match period.as_str() {
            "day" => today,
            "week" => from_ordinal(today - (today + 6) % 7).map(|_| today - (today + 6) % 7)?,
            "month" | "quarter" | "year" => {
                let (year, month, _) = from_ordinal(today)?;
                let first_month = match period.as_str() {
                    "month" => month,
                    "quarter" => ((month - 1) / 3) * 3 + 1,
                    _ => 1,
                };
                to_ordinal(year, first_month, 1)?
            }
            _ => return Ok(None),
        };
        let zero = Py::Int("0".to_owned());
        let Some(first) = py::int(spec.attr("first_period").or(&zero))? else {
            return Ok(None);
        };
        let Some(last) = py::int(spec.attr("last_period").or(&zero))? else {
            return Ok(None);
        };
        let (Int::Small(first), Int::Small(last)) = (first, last) else {
            return Err("relative date period overflow".into());
        };
        let (first, last) = if first > last {
            (last, first)
        } else {
            (first, last)
        };
        let lower_bound = shift_period(start, &period, first)?;
        let upper_bound = shift_period(start, &period, last.checked_add(1).ok_or("overflow")?)? - 1;
        Ok(Some((iso(lower_bound)?, iso(upper_bound)?)))
    }

    fn top_n_clause(
        &self,
        filter: &'a SourceFilter,
    ) -> Result<Option<(&'a Value, &'a str, &'a str)>> {
        match &filter.top_n {
            TopN::Absent => Ok(None),
            TopN::Failed => Err("top-n proof failed".into()),
            TopN::Clause {
                expression,
                direction,
                limit,
            } => Ok(Some((expression, direction, limit))),
        }
    }

    fn classify_filter(
        &self,
        raw_type: &str,
        filter: &SourceFilter,
    ) -> Result<(&'static str, String)> {
        let attrs = &filter.attrs;
        let kind = attrs.attr("filter_kind").or(&EMPTY).text()?;
        if kind == "relative_date" && self.relative_bounds(attrs)?.is_some() {
            return Ok(("supported", String::new()));
        }
        if kind == "top_n" && self.top_n_clause(filter)?.is_some() {
            return Ok(("supported", String::new()));
        }
        let manual = strip(&attrs.attr("manual_reason").or(&EMPTY).text()?).to_owned();
        if !manual.is_empty() {
            return Ok(("unsupported", manual));
        }
        if raw_type.is_empty() {
            return Ok(("supported", String::new()));
        }
        if upper(raw_type).contains("ACTION") {
            return Ok((
                "unsupported",
                "Action filter has no direct Power BI equivalent".to_owned(),
            ));
        }
        Ok(("supported", String::new()))
    }

    fn measure_names_refs(
        &self,
        filter: &SourceFilter,
        datasource: Option<&str>,
    ) -> Result<Vec<String>> {
        if logical(&filter.name) != "Measure Names" {
            return Ok(Vec::new());
        }
        let operator = filter.attrs.attr("operator").or(&EMPTY).text()?;
        if operator != "eq" && operator != "in" {
            return Ok(Vec::new());
        }
        let Py::List(values) = filter.attrs.attr("values") else {
            return Ok(Vec::new());
        };
        if values.is_empty() {
            return Ok(Vec::new());
        }
        let mut names = Vec::with_capacity(values.len());
        for value in values {
            let Some(resolved) = self.resolve_measure(&logical(&value.text()?), datasource) else {
                return Ok(Vec::new());
            };
            names.push(resolved);
        }
        let mut references: Vec<String> = Vec::new();
        for name in names {
            let reference = format!("measure:{name}");
            if !references.contains(&reference) {
                references.push(reference);
            }
        }
        Ok(references)
    }

    fn has_virtual_encoding(&self, attrs: &Py, field: &str) -> Result<bool> {
        let Py::Map(pairs) = attrs.attr("encodings") else {
            return Ok(false);
        };
        for (_, fields) in pairs {
            for name in as_list(fields)? {
                if logical(&name) == field {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn capabilities(&self) -> Result<Vec<Capability>> {
        let request = self.request;
        let mut bound = HashSet::new();
        for worksheet in &request.worksheets {
            if self.has_virtual_encoding(&worksheet.attrs, "Measure Names")? {
                let datasource = self.worksheet_datasource(&worksheet.attrs)?;
                for index in &worksheet.filters {
                    if !self
                        .measure_names_refs(&request.filters[*index], datasource.as_deref())?
                        .is_empty()
                    {
                        bound.insert(*index);
                    }
                }
            }
        }
        let mut capabilities = Vec::new();
        let mut counters: HashMap<&'static str, usize> = HashMap::new();
        let mut emit = |kind: &'static str, name: &str, status: &'static str, reason: String| {
            let counter = counters.entry(kind).or_insert(0);
            capabilities.push(Capability {
                kind,
                name: name.to_owned(),
                status,
                reason,
                index: *counter,
            });
            *counter += 1;
        };
        for dashboard in &request.dashboards {
            emit("dashboard", &dashboard.name, "supported", String::new());
        }
        for worksheet in &request.worksheets {
            emit("worksheet", &worksheet.name, "supported", String::new());
        }
        for datasource in &request.datasources {
            emit("datasource", &datasource.name, "supported", String::new());
        }
        for calculation in &request.calculations {
            match &calculation.unsupported {
                Some(Some(reason)) => emit(
                    "calculated_field",
                    &calculation.name,
                    "unsupported",
                    reason.clone(),
                ),
                _ => emit(
                    "calculated_field",
                    &calculation.name,
                    "supported",
                    String::new(),
                ),
            }
        }
        for parameter in &request.parameters {
            if parameter.secured {
                emit(
                    "source_security_policy",
                    &parameter.name,
                    "manual",
                    "Tableau identity/user filter requires explicit RLS translation review"
                        .to_owned(),
                );
            } else {
                emit("parameter", &parameter.name, "supported", String::new());
            }
        }
        for (index, filter) in request.filters.iter().enumerate() {
            let attrs = &filter.attrs;
            let raw_type = attrs
                .attr("filter_type")
                .or(attrs.attr("class"))
                .or(attrs.attr("type"))
                .or(&EMPTY)
                .text()?;
            let (status, reason) = if bound.contains(&index) {
                ("supported", String::new())
            } else if VIRTUAL.contains(&logical(&filter.name).as_str()) {
                (
                    "manual",
                    "Tableau virtual-field filter cannot be safely lowered to visual bindings"
                        .to_owned(),
                )
            } else {
                self.classify_filter(&raw_type, filter)?
            };
            emit("filter", &filter.name, status, reason);
        }
        for action in &request.actions {
            let attrs = &action.attrs;
            let command = attrs.attr("command").or(&EMPTY).text()?;
            let action_type = lower(&attrs.attr("type").or(&EMPTY).text()?);
            let target_url = attrs.attr("target_url").or(&EMPTY).text()?;
            if command == "tsc:tsl-filter" || action_type == "filter" {
                emit("action", &action.name, "supported", String::new());
            } else if !target_url.is_empty() {
                emit(
                    "action",
                    &action.name,
                    "manual",
                    "URL action execution pending".to_owned(),
                );
            } else if action_type == "highlight" || command == "tsc:brush" {
                emit(
                    "action",
                    &action.name,
                    "manual",
                    "Highlight action rendering pending".to_owned(),
                );
            } else {
                emit(
                    "action",
                    &action.name,
                    "unsupported",
                    "Unknown Tableau action semantics".to_owned(),
                );
            }
        }
        Ok(capabilities)
    }

    fn bindings(
        &self,
        attrs: &Py,
        filters: &[usize],
        datasource: Option<&str>,
        forecast: Option<&Py>,
    ) -> Result<Bindings> {
        let mut bindings = Bindings::default();
        let fields = datasource.and_then(|ds| self.lookups.fields(ds));
        let reference = |name: &str| {
            let resolved = fields.and_then(|lookup| lookup.get(name));
            self.neutral_ref(resolved.map_or(name, String::as_str), datasource)
        };
        let enabled = forecast.is_some_and(|attrs| attrs.attr("enabled").truthy());
        for (key, role) in BINDING_SOURCES {
            for field in as_list(attrs.attr(key))? {
                let name = logical(&field);
                if !VIRTUAL.contains(&name.as_str()) {
                    self.spend(bindings.roles.len() + 1)?;
                    bindings.bind(role, &field, reference(&name), enabled)?;
                }
            }
        }
        if let Py::Map(pairs) = attrs.attr("encodings") {
            for (encoding, fields) in pairs {
                let role = encoding_role(&lower(&encoding.text()?));
                for field in as_list(fields)? {
                    let name = logical(&field);
                    self.spend(bindings.roles.len() + 1)?;
                    if !VIRTUAL.contains(&name.as_str()) {
                        bindings.bind(role, &field, reference(&name), enabled)?;
                        continue;
                    }
                    if name == "Measure Names" {
                        for index in filters {
                            for reference in
                                self.measure_names_refs(&self.request.filters[*index], datasource)?
                            {
                                self.spend(bindings.roles.len() + 1)?;
                                add_role(&mut bindings.roles, role, reference);
                            }
                        }
                    }
                }
            }
        }
        Ok(bindings)
    }

    fn worksheet_sort(&self, attrs: &Py, query: &Query) -> Option<(Value, String)> {
        let Py::List(sorts) = attrs.attr("sorts") else {
            return None;
        };
        let ([sort], [dimension]) = (sorts.as_slice(), query.group_by.as_slice()) else {
            return None;
        };
        if !query.sort_by.is_empty() || dimension["kind"] != "field_ref" {
            return None;
        }
        let direction = lower(strip(&sort.attr("direction").text().ok()?));
        if !matches!(direction.as_str(), "asc" | "desc") {
            return None;
        }
        let column = sort.attr("column").or(&EMPTY).text().ok()?;
        let using = sort.attr("using").or(&EMPTY).text().ok()?;
        let (column, using) = (strip(&column), strip(&using));
        for reference in [column, using] {
            if let Some((source, _)) = reference.rsplit_once("].[")
                && source.trim_matches(['[', ']']) != query.datasource
            {
                return None;
            }
        }
        let fields = self.lookups.fields(&query.datasource);
        let resolve = |raw: &str| {
            let name = logical(raw);
            fields
                .and_then(|lookup| lookup.get(&name))
                .cloned()
                .unwrap_or(name)
        };
        if !column.is_empty() && dimension["name"] != resolve(column) {
            return None;
        }
        match sort.attr("kind").text().ok()?.as_str() {
            "alphabetic" if !column.is_empty() && using.is_empty() => {
                return Some((dimension.clone(), direction));
            }
            "shelf" | "computed" | "sort" if !using.is_empty() => {}
            _ => return None,
        }
        let pill = using.rsplit("].[").next()?.trim_matches(['[', ']']);
        text::bare_field(pill)?;
        let prefix = lower(pill.split_once(':')?.0);
        let aggregate = match prefix.as_str() {
            "cnt" | "count" => "count",
            "cntd" => "count_distinct",
            "sum" | "avg" | "min" | "max" => prefix.as_str(),
            _ => return None,
        };
        let name = self.resolve_measure(&resolve(using), Some(&query.datasource))?;
        if name.is_empty() || self.request.metrics.get(&name)? != aggregate {
            return None;
        }
        let item = query.select.iter().find(|item| {
            item["aggregation"].is_null()
                && item["expression"]["kind"] == "measure_ref"
                && item["expression"]["name"] == name
        })?;
        Some((item["expression"].clone(), direction))
    }

    fn visual_query(
        &self,
        attrs: &Py,
        bindings: &Bindings,
        filters: &[usize],
    ) -> Result<Option<Query>> {
        let roles = &bindings.roles;
        let datasources: Vec<String> = as_list(attrs.attr("datasources"))?
            .into_iter()
            .filter(|name| name != "Parameters")
            .collect();
        let datasource = if datasources.len() == 1 {
            Some(datasources[0].clone())
        } else {
            self.default_datasource.clone()
        };
        let Some(datasource) = datasource.filter(|name| !name.is_empty()) else {
            return Ok(None);
        };
        if roles.is_empty() {
            return Ok(None);
        }
        let mut select = Vec::new();
        let mut group_by = Vec::new();
        let mut seen = HashSet::new();
        for (_, reference) in roles {
            if seen.contains(reference) || !reference.contains(':') {
                continue;
            }
            seen.insert(reference.clone());
            let (kind, name) = reference.split_once(':').ok_or("reference")?;
            let expression_kind = match kind {
                "field" => "field_ref",
                "measure" => "measure_ref",
                "parameter" => "parameter_ref",
                _ => continue,
            };
            if name.is_empty() {
                continue;
            }
            let (source, operation) = bindings
                .projections
                .get(reference)
                .map_or((name, None), |(s, op)| (s.as_str(), *op));
            if kind == "measure" && !self.request.metrics.contains_key(source) {
                return Ok(None);
            }
            let expr = expression(expression_kind, source, "");
            select.push(json!({"expression": expr, "alias": name, "aggregation": operation}));
            if kind == "field" && matches!(operation, None | Some("year")) {
                if operation == Some("year") {
                    let mut year = expression("func", "year", "");
                    year["children"] = json!([expr]);
                    group_by.push(year);
                } else {
                    group_by.push(expr);
                }
            }
        }
        let mut predicates = Vec::new();
        let mut sort_by = Vec::new();
        let mut limit: Option<String> = None;
        let fields = self.lookups.fields(&datasource);
        for index in filters {
            let filter = &self.request.filters[*index];
            self.spend(1)?;
            let name = logical(&filter.name);
            let field = || {
                fields
                    .and_then(|lookup| lookup.get(&name))
                    .unwrap_or(&name)
                    .clone()
            };
            if let Some((low, high)) = self.relative_bounds(&filter.attrs)? {
                predicates.push(Predicate {
                    op: "between".to_owned(),
                    field: field(),
                    values: vec![json!(["string", low]), json!(["string", high])],
                });
                continue;
            }
            if let Some((sort_expression, direction, top)) = self.top_n_clause(filter)? {
                let children = sort_expression["children"].as_array().ok_or("children")?;
                let rewritten = if sort_expression["kind"] == "agg"
                    && children.len() == 1
                    && children[0]["kind"] == "field_ref"
                    && let Some(resolved) = children[0]["name"]
                        .as_str()
                        .and_then(|name| self.resolve_measure(name, Some(&datasource)))
                {
                    expression("measure_ref", &resolved, "")
                } else {
                    sort_expression.clone()
                };
                sort_by.push((rewritten, direction.to_owned()));
                limit = Some(match limit {
                    Some(current) if (current.len(), current.as_str()) <= (top.len(), top) => {
                        current
                    }
                    _ => top.to_owned(),
                });
                continue;
            }
            let operator = filter.attrs.attr("operator").or(&EMPTY).text()?;
            let Py::List(values) = filter.attrs.attr("values") else {
                continue;
            };
            if !PREDICATE_OPS.contains(&operator.as_str()) || values.is_empty() {
                continue;
            }
            if VIRTUAL.contains(&name.as_str()) {
                continue;
            }
            predicates.push(Predicate {
                op: operator,
                field: field(),
                values: values.iter().map(Py::encode).collect(),
            });
        }
        let mut query = Query {
            datasource,
            select,
            filters: predicates,
            group_by,
            sort_by,
            limit,
        };
        if let Some(sort) = self.worksheet_sort(attrs, &query) {
            query.sort_by.push(sort);
        }
        Ok(Some(query))
    }

    fn forecast(&self, node: Option<&Py>, roles: &mut Roles) -> Result<Option<Value>> {
        let Some(attrs) = node else {
            return Ok(None);
        };
        if !attrs.attr("enabled").truthy() {
            return Ok(None);
        }
        let time = roles
            .iter()
            .find(|(_, reference)| reference.starts_with("field:"));
        let value = roles
            .iter()
            .find(|(_, reference)| reference.starts_with("measure:"));
        let (Some((_, time)), Some((_, value))) = (time, value) else {
            return Ok(None);
        };
        let time_field = time.split_once(':').map_or("", |(_, name)| name).to_owned();
        let value_field = value
            .split_once(':')
            .map_or("", |(_, name)| name)
            .to_owned();
        let month = Py::Str("month".to_owned());
        let period = attrs.attr_or("period", &month).text()?;
        let horizon = match period.as_str() {
            "day" => 7,
            "week" => 52,
            "month" => 12,
            "quarter" => 4,
            "year" => 3,
            _ => return Err("forecast period".into()),
        };
        set_role(roles, "color", "field:Forecast Indicator");
        set_role(roles, "lower_bound", "field:Forecast Lower");
        set_role(roles, "upper_bound", "field:Forecast Upper");
        let default_confidence = Py::Int("95".to_owned());
        let zero = Py::Int("0".to_owned());
        let confidence = py::float(attrs.attr_or("confidence_level", &default_confidence))?;
        let Some(Int::Small(ignore_last)) = py::int(attrs.attr_or("ignore_last", &zero))? else {
            return Err("forecast ignore_last".into());
        };
        let seasonal = lower(&attrs.attr_or("model_family", &EMPTY).text()?) == "auto-season";
        Ok(Some(json!({
            "time_field": time_field,
            "value_field": value_field,
            "period": period,
            "horizon": horizon,
            "confidence_level": number(confidence)?,
            "ignore_last": i64::try_from(ignore_last)?,
            "fill_missing": attrs.attr("fill_missing").truthy(),
            "seasonal": seasonal,
            "prediction_intervals": attrs.attr("prediction_intervals").truthy(),
        })))
    }

    fn visual_kind(&self, mark: &str, attrs: &Py, roles: &Roles) -> Result<String> {
        let raw_text = if mark.is_empty() {
            attrs.attr("mark_type").or(&EMPTY).text()?
        } else {
            mark.to_owned()
        };
        let raw = lower(&raw_text);
        if (raw == "text" || raw == "textbox") && !roles.is_empty() {
            let references: HashSet<&str> = roles
                .iter()
                .map(|(_, reference)| reference.as_str())
                .filter(|reference| !reference.starts_with("parameter:"))
                .collect();
            if !references.is_empty() {
                let single_measure = references.len() == 1
                    && references
                        .iter()
                        .all(|reference| reference.starts_with("measure:"));
                return Ok(if single_measure { "kpi" } else { "table" }.to_owned());
            }
        }
        if raw != "automatic"
            && let Some(kind) = mark_kind(&raw)
        {
            return Ok(kind.to_owned());
        }
        let rows = as_list(attrs.attr("rows"))?;
        let columns = as_list(attrs.attr("columns"))?;
        let measures = as_list(attrs.attr("measures"))?;
        let mut channels = HashSet::new();
        let mut encoding_values = Vec::new();
        if let Py::Map(pairs) = attrs.attr("encodings") {
            for (channel, values) in pairs {
                if !as_list(values)?.is_empty() {
                    channels.insert(lower(&channel.text()?));
                }
            }
            for (_, values) in pairs {
                encoding_values.extend(as_list(values)?);
            }
        }
        let quantitative = |text: &str| QUANTITATIVE.iter().any(|marker| text.contains(marker));
        let has_quantitative_encoding = encoding_values
            .iter()
            .any(|value| quantitative(&fold(value)));
        let row_text = fold(&rows.join(" "));
        let column_text = fold(&columns.join(" "));
        if row_text.contains("latitude") && column_text.contains("longitude") {
            return Ok("map".to_owned());
        }
        if row_text.contains("longitude") && column_text.contains("latitude") {
            return Ok("map".to_owned());
        }
        if channels.contains("geometry") {
            return Ok("map".to_owned());
        }
        let scatter_mark = raw == "circle"
            || raw == "shape"
            || (raw == "automatic" && (channels.contains("lod") || channels.contains("detail")));
        if scatter_mark && quantitative(&row_text) && quantitative(&column_text) {
            return Ok("scatter".to_owned());
        }
        if channels.contains("size") {
            return Ok("treemap".to_owned());
        }
        let shelf: Vec<&String> = rows.iter().chain(columns.iter()).collect();
        if !shelf.is_empty() && shelf.iter().any(|field| quantitative(&lower(field))) {
            return Ok("bar".to_owned());
        }
        let has_measure_role = roles
            .iter()
            .any(|(_, reference)| reference.starts_with("measure:"));
        let within = |allowed: &[&str]| {
            channels
                .iter()
                .all(|channel| allowed.contains(&channel.as_str()))
        };
        if shelf.is_empty()
            && (has_quantitative_encoding || has_measure_role)
            && within(&["text", "label", "lod", "color"])
        {
            return Ok("kpi".to_owned());
        }
        if shelf.is_empty() && within(&["text", "label"]) && !channels.is_empty() {
            return Ok("text_box".to_owned());
        }
        if shelf.is_empty() && channels.contains("label") && channels.contains("color") {
            return Ok("kpi".to_owned());
        }
        let title = strip(&attrs.attr("title").or(&EMPTY).text()?).to_owned();
        if !title.is_empty()
            && rows.is_empty()
            && columns.is_empty()
            && measures.is_empty()
            && channels.is_empty()
        {
            return Ok("text_box".to_owned());
        }
        if !measures.is_empty() && rows.is_empty() && columns.is_empty() {
            return Ok("kpi".to_owned());
        }
        Ok("table".to_owned())
    }

    fn coordinate(attrs: &Py, key: &str, alternate: Option<&str>) -> Result<f64> {
        let zero = Py::Int("0".to_owned());
        let fallback = alternate.map_or(&zero, |name| attrs.attr_or(name, &zero));
        py::float(attrs.attr_or(key, fallback).or(&zero))
    }

    fn geometry(attrs: &Py, normalized: bool) -> Result<Geometry> {
        let mut x = Self::coordinate(attrs, "x", None)?;
        let mut y = Self::coordinate(attrs, "y", None)?;
        let mut width = Self::coordinate(attrs, "w", Some("width"))?;
        let mut height = Self::coordinate(attrs, "h", Some("height"))?;
        if normalized {
            x = x * 1280.0 / 100000.0;
            width = width * 1280.0 / 100000.0;
            y = y * 720.0 / 100000.0;
            height = height * 720.0 / 100000.0;
        }
        let zero = Py::Int("0".to_owned());
        let Some(Int::Small(z)) = py::int(attrs.attr_or("z_order", &zero).or(&zero))? else {
            return Err("z_order conversion".into());
        };
        let geometry = Geometry {
            x,
            y,
            width,
            height,
            z: i64::try_from(z)?,
            floating: attrs.attr("floating").truthy(),
            hidden: attrs
                .attr("hidden-by-user")
                .text()?
                .eq_ignore_ascii_case("true"),
            full: true,
        };
        geometry.presentation()?;
        Ok(geometry)
    }

    fn normalized_layout(&self, dashboard: &Dashboard) -> Result<bool> {
        for zone in &dashboard.zones {
            let values = [
                Self::coordinate(&zone.attrs, "x", None)?,
                Self::coordinate(&zone.attrs, "y", None)?,
                Self::coordinate(&zone.attrs, "w", Some("width"))?,
                Self::coordinate(&zone.attrs, "h", Some("height"))?,
            ];
            if values.iter().map(|value| value.abs()).fold(0.0, f64::max) > 5000.0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn liveness(&self, kind: &str, geometry: &Geometry, filters: &[usize]) -> &'static str {
        let height = if geometry.full { geometry.height } else { 48.0 };
        if kind == "text_box" || (kind == "table" && height < 48.0) {
            return "decorative";
        }
        if filters.iter().any(|index| {
            self.request
                .empty_set_calculations
                .contains(&logical(&self.request.filters[*index].name))
        }) {
            return "allows_empty_state";
        }
        "requires_marks"
    }

    fn control_liveness(&self, reference: &str) -> &'static str {
        let (kind, name) = reference.split_once(':').unwrap_or((reference, ""));
        if (kind == "parameter" && self.request.empty_set_parameters.contains(name))
            || (kind == "field" && self.request.empty_set_calculations.contains(name))
        {
            "allows_empty_state"
        } else {
            "requires_marks"
        }
    }

    fn presentation(&self, visual: &Visual, projections: &Projections) -> Result<Value> {
        let datasource = visual
            .query
            .as_ref()
            .map(|query| query.datasource.as_str())
            .or(self.default_datasource.as_deref())
            .unwrap_or("");
        let names = self.lookups.field_display.get(datasource);
        let mut bindings = Vec::new();
        for (index, (role, reference)) in visual.roles.iter().enumerate() {
            self.spend(1)?;
            let mut family = role_family(role);
            if visual.kind == "table" && family == "detail" {
                family = "row";
            }
            let Some(field_role) = field_role(family) else {
                continue;
            };
            let field = reference
                .split_once(':')
                .map_or(reference.as_str(), |(_, name)| name);
            let (field, operation) = projections
                .get(reference)
                .map_or((field, None), |(name, op)| (name.as_str(), *op));
            let display = names
                .and_then(|names| names.get(field))
                .filter(|name| !name.is_empty())
                .map_or(field, String::as_str);
            bindings.push(json!({
                "binding_id": format!("{}::{}_{}", visual.name, role, index),
                "field_name": field,
                "aggregation": operation,
                "role": field_role,
                "display_name": display,
            }));
        }
        Ok(json!({
            "visual_id": visual.name,
            "intent": intent(&visual.kind),
            "title": visual.title,
            "geometry": visual.geometry.presentation()?,
            "bindings": bindings,
        }))
    }

    fn datasource_for_reference(&self, value: &Py) -> Result<String> {
        let raw = strip(&value.or(&EMPTY).text()?).to_owned();
        if raw.is_empty() {
            return Ok(String::new());
        }
        let request = self.request;
        if request
            .datasources
            .iter()
            .any(|datasource| datasource.name == raw)
        {
            return Ok(raw);
        }
        let mut captions = Vec::new();
        for datasource in &request.datasources {
            if strip(&datasource.attrs.attr("caption").or(&EMPTY).text()?) == raw {
                captions.push(datasource.name.clone());
            }
        }
        if captions.len() == 1 {
            return Ok(captions.remove(0));
        }
        if let Some(worksheet) = request
            .worksheets
            .iter()
            .find(|worksheet| worksheet.name == raw)
        {
            let dependencies = as_list(worksheet.attrs.attr("datasources"))?;
            if dependencies.len() == 1 {
                return Ok(dependencies[0].clone());
            }
        }
        let names: Vec<&String> = request
            .datasources
            .iter()
            .map(|datasource| &datasource.name)
            .filter(|name| *name != "Parameters")
            .collect();
        Ok(if names.len() == 1 {
            names[0].clone()
        } else {
            String::new()
        })
    }

    fn controls(
        &self,
        dashboard: &Dashboard,
        sheets: &[String],
        normalized: bool,
        page_datasources: &HashSet<String>,
    ) -> Result<(Vec<Visual>, Vec<Value>, Vec<Value>)> {
        let mut visuals = Vec::new();
        let mut interactions = Vec::new();
        let mut conditions = Vec::new();
        let Py::List(controls) = dashboard.attrs.attr_or("controls", &EMPTY_LIST) else {
            return Ok((visuals, interactions, conditions));
        };
        for (index, raw) in controls.iter().enumerate() {
            if !raw.is_map() {
                continue;
            }
            let control_id = format!("{}::control_{index}", dashboard.name);
            let mut field_name = strip(
                &raw.attr("field")
                    .or(raw.attr("parameter"))
                    .or(&EMPTY)
                    .text()?,
            )
            .to_owned();
            let mut control_datasource = String::new();
            if raw.attr("field").truthy() {
                control_datasource = self.datasource_for_reference(raw.attr("datasource"))?;
                if control_datasource.is_empty() && !field_name.is_empty() {
                    let clean = logical(&field_name);
                    let owners: Vec<&String> = self
                        .lookups
                        .field_names
                        .iter()
                        .filter(|(_, lookup)| {
                            lookup.contains_key(&field_name) || lookup.contains_key(&clean)
                        })
                        .map(|(name, _)| name)
                        .collect();
                    if owners.len() == 1 {
                        control_datasource = owners[0].clone();
                    }
                }
                if control_datasource.is_empty()
                    && page_datasources.len() == 1
                    && let Some(only) = page_datasources.iter().next()
                {
                    control_datasource = only.clone();
                }
                if !control_datasource.is_empty()
                    && let Some(resolved) = self
                        .lookups
                        .fields(&control_datasource)
                        .and_then(|lookup| lookup.get(&field_name))
                {
                    field_name = resolved.clone();
                }
            }
            let reference = if field_name.is_empty() {
                String::new()
            } else {
                let control_ds =
                    (!control_datasource.is_empty()).then_some(control_datasource.as_str());
                self.neutral_ref(&logical(&field_name), control_ds)
            };
            let layout = raw.attr("layout");
            let geometry = if layout.is_map() {
                Self::geometry(layout, normalized)?
            } else {
                Geometry::mode_only()
            };
            let mut title = display_title(
                &raw.attr("title").or(raw.attr("type")).or(&EMPTY).text()?,
                &field_name,
                &HashMap::new(),
            );
            let authored = strip(&raw.attr("title").or(&EMPTY).text()?).to_owned();
            if let Some(parameter_title) = self
                .lookups
                .parameter_display
                .get(&field_name)
                .filter(|name| !name.is_empty())
                && (authored.is_empty() || logical(&authored) == field_name)
            {
                title = parameter_title.clone();
            }
            let mut roles = if reference.is_empty() {
                Vec::new()
            } else {
                vec![("filter_target".to_owned(), reference.clone())]
            };
            if raw.attr("set_parameter").truthy() {
                let name = raw.attr("set_parameter").text()?;
                roles.push(("value".to_owned(), format!("parameter:{name}")));
            }
            let mut visual = Visual {
                name: control_id.clone(),
                kind: "slicer".to_owned(),
                page: dashboard.name.clone(),
                title: title.clone(),
                roles,
                geometry,
                query: None,
                forecast: None,
                liveness: self.control_liveness(&reference),
                format: None,
            };
            if !control_datasource.is_empty() {
                materialize(&mut visual, &control_datasource);
            }
            visuals.push(visual);
            let values: Vec<Value> = match raw.attr("values") {
                Py::List(values) => values
                    .iter()
                    .filter(|value| !matches!(value, Py::None))
                    .map(Py::encode)
                    .collect(),
                _ => Vec::new(),
            };
            for target in sheets {
                self.spend(1)?;
                interactions.push(json!({
                    "name": format!("{control_id}->{target}"),
                    "source": control_id,
                    "target": target,
                    "kind": "filter",
                    "data_role": reference,
                    "values": values,
                }));
            }
            let sentinel = match raw.attr("values") {
                Py::List(items) => {
                    let present: Vec<&Py> = items
                        .iter()
                        .filter(|value| !matches!(value, Py::None))
                        .collect();
                    present.len() == 1
                        && matches!(present[0], Py::Str(text)
                            if ["all", "(all)", "%all%", "*"].contains(&fold(strip(text)).as_str()))
                }
                _ => false,
            };
            let condition_values = if sentinel { Vec::new() } else { values };
            conditions.push(json!({
                "filter_id": control_id,
                "name": title,
                "target_field": if field_name.is_empty() { control_id.clone() } else { field_name },
                "operator": if condition_values.len() > 1 { "in" } else { "equals" },
                "values": condition_values,
                "scope": "page",
                "target_visual_ids": sheets,
                "is_interactive_slicer": true,
            }));
        }
        Ok((visuals, interactions, conditions))
    }

    fn cross_filters(&self, dashboard: &Dashboard, names: &[String]) -> Result<Vec<Rule>> {
        let mut rules = Vec::new();
        for (index, action) in self.request.actions.iter().enumerate() {
            let attrs = &action.attrs;
            let source_dashboard = attrs.attr("source_dashboard").or(&EMPTY).text()?;
            let source_worksheet = attrs.attr("source_worksheet").or(&EMPTY).text()?;
            if (!source_dashboard.is_empty() && source_dashboard != dashboard.name)
                || source_worksheet.is_empty()
            {
                continue;
            }
            if attrs.attr("target_url").truthy() {
                continue;
            }
            let prefix = format!("{}::{}", dashboard.name, source_worksheet);
            let nested = format!("{prefix}::");
            let sources: Vec<&String> = names
                .iter()
                .filter(|name| **name == prefix || name.starts_with(&nested))
                .collect();
            if sources.is_empty() {
                continue;
            }
            let command = attrs.attr("command").or(&EMPTY).text()?;
            let action_type = attrs.attr("type").or(&EMPTY).text()?;
            let behavior = if command == "tsc:tsl-filter" || action_type == "filter" {
                "filter"
            } else {
                "highlight"
            };
            for source in sources {
                self.spend(names.len())?;
                rules.push(Rule {
                    id: format!("{}::action_{index}_{}", dashboard.name, action.name),
                    source: source.clone(),
                    targets: names
                        .iter()
                        .filter(|name| *name != source)
                        .cloned()
                        .collect(),
                    behavior,
                });
            }
        }
        Ok(rules)
    }

    fn declared_paths(&self) -> Result<Vec<DrillPath>> {
        let mut paths: Vec<DrillPath> = Vec::new();
        for datasource in &self.request.datasources {
            let Py::List(raw_paths) = datasource.attrs.attr_or("drill_paths", &EMPTY_LIST) else {
                continue;
            };
            let lookup = self.lookups.fields(&datasource.name);
            for raw_path in raw_paths {
                if !raw_path.is_map() {
                    continue;
                }
                let mut levels = Vec::new();
                for level in raw_path.attr_or("levels", &EMPTY_LIST).iterate()? {
                    let level = level.text()?;
                    if !level.is_empty() {
                        levels.push(lookup_field(lookup, &level));
                    }
                }
                if levels.len() < 2 {
                    continue;
                }
                let item = (
                    datasource.name.clone(),
                    raw_path.attr("name").or(&EMPTY).text()?,
                    levels,
                );
                self.spend(paths.len() + 1)?;
                if !paths.contains(&item) {
                    paths.push(item);
                }
            }
        }
        Ok(paths)
    }

    fn page_drills<'v>(
        &self,
        page: &str,
        visuals: impl Iterator<Item = &'v Visual>,
        declared: &[DrillPath],
    ) -> Result<Vec<Value>> {
        let mut drills = Vec::new();
        for visual in visuals {
            self.spend(declared.len() + 1)?;
            let levels = axis_levels(visual);
            let Some(query) = &visual.query else {
                continue;
            };
            if levels.is_empty() {
                continue;
            }
            if declared.iter().any(|(datasource, _, path)| {
                *datasource == query.datasource && belongs(&levels, path)
            }) {
                drills.push(json!({
                    "drill_id": format!("{page}:source-drill:{}", visual.name),
                    "target_visual_id": visual.name,
                    "hierarchy_levels": levels,
                }));
            }
        }
        Ok(drills)
    }

    fn drill_interactions(drills: &[Value], output: &mut Output) {
        for drill in drills {
            output.interactions.push(json!({
                "name": drill["drill_id"],
                "source": drill["target_visual_id"],
                "target": drill["target_visual_id"],
                "kind": "drill",
                "data_role": "",
                "values": [],
            }));
        }
    }

    fn worksheet_zone(&self, zone: &Zone) -> Result<bool> {
        let kind = lower(
            &zone
                .attrs
                .attr("type-v2")
                .or(zone.attrs.attr("type"))
                .or(&EMPTY)
                .text()?,
        );
        let name = zone.attrs.attr("name").or(&zone.name).or(&EMPTY).text()?;
        Ok(kind == "worksheet" || (kind.is_empty() && self.by_name.contains_key(name.as_str())))
    }

    fn dashboard(
        &self,
        dashboard: &Dashboard,
        declared: &[DrillPath],
        output: &mut Output,
    ) -> Result<()> {
        let mut sheets: Vec<String> = Vec::new();
        let mut page_visuals = Vec::new();
        let mut zones = Vec::new();
        for zone in &dashboard.zones {
            if self.worksheet_zone(zone)? {
                zones.push(zone);
            }
        }
        let normalized = self.normalized_layout(dashboard)?;
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut page_datasources = HashSet::new();
        for zone in zones {
            self.spend(1)?;
            let reference = zone.attrs.attr("name").or(&zone.name).or(&EMPTY).text()?;
            let worksheet = self
                .by_name
                .get(reference.as_str())
                .map(|index| &self.request.worksheets[*index]);
            let attrs = worksheet.map_or(&EMPTY_MAP, |worksheet| &worksheet.attrs);
            let mark = worksheet.map_or("", |worksheet| worksheet.mark.as_str());
            let base = format!("{}::{}", dashboard.name, reference);
            let occurrence = counts.get(&base).copied().unwrap_or(0);
            counts.insert(base.clone(), occurrence + 1);
            let name = if occurrence == 0 {
                base
            } else {
                let suffix = match zone.attrs.get("id") {
                    Some(value) => value.text()?,
                    None => occurrence.to_string(),
                };
                format!("{base}::{suffix}")
            };
            sheets.push(name.clone());
            let filters: &[usize] = worksheet.map_or(&[], |worksheet| &worksheet.filters);
            let ws_datasource = self.worksheet_datasource(attrs)?;
            let bindings = self.bindings(
                attrs,
                filters,
                ws_datasource.as_deref(),
                worksheet.and_then(|ws| ws.forecast.as_ref()),
            )?;
            let query = self.visual_query(attrs, &bindings, filters)?;
            let mut roles = bindings.roles;
            let forecast = self.forecast(
                worksheet.and_then(|worksheet| worksheet.forecast.as_ref()),
                &mut roles,
            )?;
            let kind = if forecast.is_some() {
                "line".to_owned()
            } else {
                self.visual_kind(mark, attrs, &roles)?
            };
            let geometry = Self::geometry(&zone.attrs, normalized)?;
            let title = display_title(
                &attrs.attr("title").or(&EMPTY).text()?,
                &reference,
                &self.lookups.parameter_values,
            );
            let liveness = self.liveness(&kind, &geometry, filters);
            let format = self.visual_format(
                &kind,
                &roles,
                &bindings.projections,
                ws_datasource.as_deref(),
            );
            let visual = Visual {
                name,
                kind,
                page: dashboard.name.clone(),
                title,
                roles,
                geometry,
                query,
                forecast,
                liveness,
                format,
            };
            if let Some(query) = &visual.query {
                page_datasources.insert(query.datasource.clone());
            }
            page_visuals.push(self.presentation(&visual, &bindings.projections)?);
            output.visuals.push(visual);
        }
        let (mut controls, interactions, conditions) =
            self.controls(dashboard, &sheets, normalized, &page_datasources)?;
        if page_datasources.len() == 1
            && let Some(datasource) = page_datasources.iter().next()
        {
            for control in &mut controls {
                if control.query.is_none() {
                    materialize(control, datasource);
                }
            }
        }
        for control in &controls {
            page_visuals.push(self.presentation(control, &Projections::new())?);
        }
        output.visuals.extend(controls);
        output.interactions.extend(interactions);
        let rules = self.cross_filters(dashboard, &sheets)?;
        for rule in &rules {
            for target in &rule.targets {
                self.spend(1)?;
                output.interactions.push(json!({
                    "name": format!("{}->{}", rule.id, target),
                    "source": rule.source,
                    "target": target,
                    "kind": rule.behavior,
                    "data_role": "",
                    "values": [],
                }));
            }
        }
        output.presentation_pages.push(json!({
            "page_id": dashboard.name,
            "name": dashboard.name,
            "display_name": dashboard.name,
            "visuals": page_visuals,
        }));
        let drills = self.page_drills(
            &dashboard.name,
            output
                .visuals
                .iter()
                .filter(|visual| visual.page == dashboard.name),
            declared,
        )?;
        Self::drill_interactions(&drills, output);
        output.interaction_pages.push(json!({
            "page_id": dashboard.name,
            "filters": conditions,
            "cross_filters": rules.iter().map(|rule| json!({
                "rule_id": rule.id,
                "source_visual_id": rule.source,
                "target_visual_ids": rule.targets,
                "behavior": rule.behavior,
            })).collect::<Vec<_>>(),
            "drills": drills,
        }));
        Ok(())
    }

    fn standalone(
        &self,
        worksheet: &Worksheet,
        declared: &[DrillPath],
        output: &mut Output,
    ) -> Result<()> {
        self.spend(1)?;
        let ws_datasource = self.worksheet_datasource(&worksheet.attrs)?;
        let bindings = self.bindings(
            &worksheet.attrs,
            &worksheet.filters,
            ws_datasource.as_deref(),
            worksheet.forecast.as_ref(),
        )?;
        let query = self.visual_query(&worksheet.attrs, &bindings, &worksheet.filters)?;
        let mut roles = bindings.roles;
        let forecast = self.forecast(worksheet.forecast.as_ref(), &mut roles)?;
        let kind = if forecast.is_some() {
            "line".to_owned()
        } else {
            self.visual_kind(&worksheet.mark, &worksheet.attrs, &roles)?
        };
        let geometry = Geometry {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 700.0,
            z: 0,
            floating: false,
            hidden: false,
            full: true,
        };
        let title = display_title(
            &worksheet.attrs.attr("title").or(&EMPTY).text()?,
            &worksheet.name,
            &self.lookups.parameter_values,
        );
        let liveness = self.liveness(&kind, &geometry, &worksheet.filters);
        let format = self.visual_format(
            &kind,
            &roles,
            &bindings.projections,
            ws_datasource.as_deref(),
        );
        let visual = Visual {
            name: worksheet.name.clone(),
            kind,
            page: worksheet.name.clone(),
            title,
            roles,
            geometry,
            query,
            forecast,
            liveness,
            format,
        };
        output.presentation_pages.push(json!({
            "page_id": worksheet.name,
            "name": worksheet.name,
            "display_name": worksheet.name,
            "visuals": [self.presentation(&visual, &bindings.projections)?],
        }));
        let drills = self.page_drills(&worksheet.name, std::iter::once(&visual), declared)?;
        Self::drill_interactions(&drills, output);
        output.interaction_pages.push(json!({
            "page_id": worksheet.name,
            "filters": [],
            "cross_filters": [],
            "drills": drills,
        }));
        output.visuals.push(visual);
        Ok(())
    }

    fn resolve_parameter(&self, value: &Py) -> Result<String> {
        let raw = value.or(&EMPTY).text()?;
        Ok(lookup_field(Some(&self.lookups.parameter_names), &raw))
    }

    fn resolve_field(&self, value: &Py, datasource: &str) -> Result<String> {
        let mut raw = value.or(&EMPTY).text()?;
        let mut datasource = datasource.to_owned();
        if let Some(found) = text::qualified_full(&raw) {
            let resolved = self.datasource_for_reference(&Py::Str(found.source))?;
            if !resolved.is_empty() {
                datasource = resolved;
            }
            raw = found.field;
        }
        Ok(lookup_field(self.lookups.fields(&datasource), &raw))
    }

    fn resolve_fields(&self, values: &Py, datasource: &str) -> Result<Vec<String>> {
        let mut resolved = Vec::new();
        if let Py::List(items) = values {
            for item in items {
                if !item.text()?.is_empty() {
                    resolved.push(self.resolve_field(item, datasource)?);
                }
            }
        }
        Ok(resolved)
    }

    fn navigator(
        &self,
        dashboard: &Dashboard,
        raw: &Py,
        normalized: bool,
        instance: String,
    ) -> Result<Option<Value>> {
        let config = raw.attr_or("config", &EMPTY_MAP);
        let parameters = config.attr_or("parameters", &EMPTY_MAP);
        let worksheet = config.attr_or("worksheet", &EMPTY_MAP);
        let options = config.attr_or("options", &EMPTY_MAP);
        if !parameters.is_map() || !worksheet.is_map() {
            return Ok(None);
        }
        let raw_fields = parameters.attr_or("fields", &EMPTY_LIST);
        let worksheet_fields = worksheet.attr_or("fields", &EMPTY_LIST);
        let mut datasource = self.datasource_for_reference(worksheet.attr("datasource"))?;
        if datasource.is_empty() {
            datasource = self.datasource_for_reference(worksheet.attr("name"))?;
        }
        let mode = config.attr("type").or(&EMPTY).text()?;
        if mode != "recursive" && mode != "flat" {
            return Ok(None);
        }
        let source_name = worksheet.attr("name").or(&EMPTY).text()?;
        let id_field = self.resolve_field(worksheet.attr("childId"), &datasource)?;
        let label_field = self.resolve_field(worksheet.attr("childLabel"), &datasource)?;
        let filter_field = self.resolve_field(worksheet.attr("filter"), &datasource)?;
        let mut path = Vec::new();
        if let Py::List(items) = raw_fields {
            for item in items {
                if !item.text()?.is_empty() {
                    path.push(self.resolve_parameter(item)?);
                }
            }
        }
        let mut selection = Map::new();
        selection.insert("path".to_owned(), json!(path));
        if parameters.attr("childIdEnabled").truthy() {
            selection.insert(
                "id".to_owned(),
                json!(self.resolve_parameter(parameters.attr("childId"))?),
            );
        }
        if parameters.attr("childLabelEnabled").truthy() {
            selection.insert(
                "label".to_owned(),
                json!(self.resolve_parameter(parameters.attr("childLabel"))?),
            );
        }
        let depth = self.resolve_parameter(parameters.attr("level"))?;
        if !depth.is_empty() {
            selection.insert("depth".to_owned(), json!(depth));
        }
        let separator_default = Py::Str("|".to_owned());
        let separator = config.attr("separator").or(&separator_default).text()?;
        let geometry = if raw.attr("geometry").is_map() {
            Self::geometry(raw.attr("geometry"), normalized)?.presentation()?
        } else {
            json!({})
        };
        let parent_field = self.resolve_field(worksheet.attr("parentId"), &datasource)?;
        let path_fields = self.resolve_fields(worksheet_fields, &datasource)?;
        let mut source_selection = Map::new();
        source_selection.insert(
            "listen".to_owned(),
            json!(options.is_map() && options.attr("dashboardListenersEnabled").truthy()),
        );
        if worksheet.attr("enableMarkSelection").truthy() && !id_field.is_empty() {
            source_selection.insert("emit_field".to_owned(), json!(id_field));
        }
        let mut contract = json!({
            "kind": "hierarchy",
            "navigation_id": instance,
            "page_id": dashboard.name,
            "source_visual_id": format!("{}::{}", dashboard.name, source_name),
            "mode": mode,
            "path_separator": separator,
            "geometry": geometry,
            "data": {
                "id_field": id_field,
                "label_field": label_field,
                "parent_field": parent_field,
                "path_fields": path_fields,
            },
            "selection_parameters": selection,
            "source_selection": source_selection,
            "searchable": options.is_map() && options.attr("searchEnabled").truthy(),
        });
        if worksheet.attr("filterEnabled").truthy() && !filter_field.is_empty() {
            contract["filter"] = json!({"target_field": filter_field, "value_field": filter_field});
        }
        Ok(Some(contract))
    }

    fn navigators(&self) -> Result<Vec<Value>> {
        let mut navigators = Vec::new();
        let mut seen = HashSet::new();
        for dashboard in &self.request.dashboards {
            let normalized = self.normalized_layout(dashboard)?;
            let Py::List(raw_navigators) =
                dashboard.attrs.attr_or("hierarchy_navigators", &EMPTY_LIST)
            else {
                continue;
            };
            for raw in raw_navigators {
                self.spend(1)?;
                if !raw.is_map() {
                    continue;
                }
                let instance = raw.attr("instance_id").or(&EMPTY).text()?;
                if !raw.attr_or("config", &EMPTY_MAP).is_map() {
                    continue;
                }
                if !seen.insert((dashboard.name.clone(), instance.clone())) {
                    continue;
                }
                if let Some(contract) = self.navigator(dashboard, raw, normalized, instance)? {
                    navigators.push(contract);
                }
            }
        }
        Ok(navigators)
    }

    fn source_metadata(&self) -> Value {
        let source = &self.request.source;
        let name = if source.artifact_path.is_empty() {
            ""
        } else {
            source
                .artifact_path
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or("")
        };
        json!({
            "origin": source.origin_kind,
            "artifact_path": source.artifact_path,
            "artifact_name": name,
            "artifact_hash": source.artifact_hash,
            "source_ast_schema_version": source.schema_version,
        })
    }

    fn metadata(
        &self,
        capabilities: &[Value],
        statuses: &[&'static str],
        declared: &[DrillPath],
    ) -> Result<Value> {
        let request = self.request;
        let mut calculated_fields = Vec::new();
        for (index, calculation) in request.calculations.iter().enumerate() {
            calculated_fields.push(json!({
                "name": calculation.name,
                "formula": calculation.attrs.attr("formula").or(&EMPTY).text()?,
                "datatype": calculation.attrs.attr("datatype").or(&EMPTY).text()?,
                "status": statuses.get(index).copied().unwrap_or("unsupported"),
            }));
        }
        Ok(json!({
            "source": self.source_metadata(),
            "drill_paths": declared.iter().map(|(datasource, name, levels)| json!({
                "name": name,
                "levels": levels,
                "datasource": datasource,
            })).collect::<Vec<_>>(),
            "navigation_contracts": self.navigators()?,
            "semantic_ir": {
                "schema_version": request.source.semantic_schema_version,
                "source_schema_version": request.source.schema_version,
                "capabilities": capabilities,
            },
            "calculated_fields": calculated_fields,
            "diagnostics": capabilities.iter().filter(|capability| capability["status"] != "supported").cloned().collect::<Vec<_>>(),
            "source_counts": {
                "dashboards": request.dashboards.len(),
                "worksheets": request.worksheets.len(),
                "datasources": request.datasources.len(),
                "calculations": request.calculations.len(),
                "parameters": request.parameters.len(),
                "filters": request.filters.len(),
                "capabilities": capabilities.len(),
            },
            "limits": LIMITS,
        }))
    }

    fn run(&self) -> Result<Value> {
        let request = self.request;
        let capabilities = self.capabilities()?;
        let mut placed = HashSet::new();
        for dashboard in &request.dashboards {
            for zone in &dashboard.zones {
                let name = zone.attrs.attr("name").or(&zone.name).or(&EMPTY).text()?;
                if self.worksheet_zone(zone)? {
                    placed.insert(name);
                }
            }
        }
        let declared = self.declared_paths()?;
        let mut output = Output::default();
        for dashboard in &request.dashboards {
            self.dashboard(dashboard, &declared, &mut output)?;
        }
        for worksheet in &request.worksheets {
            if !placed.contains(&worksheet.name) {
                self.standalone(worksheet, &declared, &mut output)?;
            }
        }
        let mut filters = Vec::new();
        for visual in &output.visuals {
            let Some(query) = &visual.query else {
                continue;
            };
            for (index, predicate) in query.filters.iter().enumerate() {
                self.spend(1)?;
                filters.push(json!({
                    "name": format!("{}::filter_{index}", visual.name),
                    "target": expression("field_ref", &predicate.field, &query.datasource),
                    "operator": predicate.op,
                    "values": predicate.values,
                    "applies_to": [format!("visual:{}", visual.name)],
                }));
            }
        }
        let capability_values: Vec<Value> = capabilities
            .iter()
            .map(|capability| {
                json!({
                    "kind": capability.kind,
                    "name": capability.name,
                    "status": capability.status,
                    "reason": capability.reason,
                    "source_index": capability.index,
                })
            })
            .collect();
        let statuses: Vec<&'static str> = capabilities
            .iter()
            .filter(|capability| capability.kind == "calculated_field")
            .map(|capability| capability.status)
            .collect();
        let metadata = self.metadata(&capability_values, &statuses, &declared)?;
        let visuals = output
            .visuals
            .iter()
            .map(Visual::spec)
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({
            "protocol": PROTOCOL,
            "status": "ok",
            "capabilities": capability_values,
            "visuals": visuals,
            "interactions": output.interactions,
            "filters": filters,
            "presentation_pages": output.presentation_pages,
            "interaction_pages": output.interaction_pages,
            "metadata": metadata,
            "safe_metadata": {
                "origin": request.origin,
                "source": self.source_metadata(),
            },
        }))
    }
}

fn materialize(visual: &mut Visual, datasource: &str) {
    let target = visual
        .roles
        .iter()
        .find(|(role, _)| role == "filter_target")
        .map(|(_, reference)| reference.as_str())
        .unwrap_or("");
    if let Some(name) = target.strip_prefix("field:") {
        visual.query = Some(Query::control(datasource, name));
    }
}

pub fn compile(value: &Value) -> Result<Value> {
    let request = Request::parse(value)?;
    Compiler::new(&request)?.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tagged(value: Value) -> Value {
        match value {
            Value::Null => json!(["null", null]),
            Value::Bool(flag) => json!(["boolean", flag]),
            Value::Number(number) if number.is_i64() => json!(["integer", number.to_string()]),
            Value::Number(number) => json!(["decimal", number.to_string()]),
            Value::String(text) => json!(["string", text]),
            Value::Array(items) => json!([
                "sequence",
                items.into_iter().map(tagged).collect::<Vec<_>>()
            ]),
            Value::Object(map) => json!([
                "mapping",
                map.into_iter()
                    .map(|(key, value)| json!([["string", key], tagged(value)]))
                    .collect::<Vec<_>>()
            ]),
        }
    }

    fn request(worksheet_attrs: Value, zone_attrs: Value, filter_attrs: Value) -> Value {
        json!({
            "protocol": PROTOCOL,
            "origin": "tableau",
            "today": 739_000,
            "source": {
                "schema_version": "1.0.0",
                "origin_kind": "tableau",
                "artifact_path": "C:\\x/Book.twb",
                "artifact_hash": "",
                "semantic_schema_version": "1.0.0",
            },
            "model": {"metrics": [{"name": "Sales", "aggregation": "sum", "entity": "ds"}], "parameters": [], "fields": []},
            "dashboards": [{
                "name": "Dash",
                "attributes": tagged(json!({"controls": [{"field": "Region", "values": ["(All)"]}]})),
                "zones": [{"name": "Sheet", "attributes": tagged(zone_attrs)}],
            }],
            "worksheets": [{
                "name": "Sheet",
                "attributes": tagged(worksheet_attrs),
                "mark": "bar",
                "forecast": null,
                "filters": [0],
            }],
            "datasources": [{
                "name": "ds",
                "attributes": tagged(json!({"caption": "Orders"})),
                "fields": [
                    {"name": "[Region]", "attributes": tagged(json!({"caption": "Area"})), "unnamed": []},
                    {"name": "[Sales]", "attributes": tagged(json!({})), "unnamed": []},
                ],
            }],
            "calculations": [],
            "parameters": [],
            "filters": [{"name": "[ds].[none:Region:nk]", "attributes": tagged(filter_attrs), "top_n": null}],
            "actions": [],
        })
    }

    #[test]
    fn compiles_dashboard_visual_controls_and_filters() {
        let output = compile(&request(
            json!({"rows": ["[ds].[none:Region:nk]"], "columns": ["[ds].[sum:Sales:qk]"], "datasources": ["ds"]}),
            json!({"x": 10, "y": "20", "w": 300.5, "h": 200, "type-v2": "worksheet"}),
            json!({"operator": "in", "values": ["East", 1]}),
        ))
        .unwrap();
        let visual = &output["visuals"][0];
        assert_eq!(visual["name"], "Dash::Sheet");
        assert_eq!(visual["kind"], "bar");
        assert_eq!(
            visual["data_roles"],
            json!({"x_axis": "measure:Sales", "y_axis": "field:Region"})
        );
        assert_eq!(visual["geometry"]["y"], json!(20.0));
        assert_eq!(visual["query"]["group_by"][0]["name"], "Region");
        assert_eq!(
            visual["query"]["filters"][0]["values"][1],
            json!(["integer", "1"])
        );
        assert_eq!(output["filters"][0]["target"]["entity"], "ds");
        let control = &output["visuals"][1];
        assert_eq!(control["query"]["from_datasource"], "ds");
        let condition = &output["interaction_pages"][0]["filters"][0];
        assert_eq!(condition["values"], json!([]));
        assert_eq!(condition["operator"], "equals");
        let bindings = &output["presentation_pages"][0]["visuals"][0]["bindings"];
        assert_eq!(bindings[1]["display_name"], "Area");
        assert_eq!(output["metadata"]["source"]["artifact_name"], "Book.twb");
        assert_eq!(output["capabilities"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn count_pills_keep_the_customer_grain_and_distinct_alias() {
        let output = compile(&request(
            json!({
                "rows": ["none:Customer:nk"],
                "columns": ["cnt:Receipt:qk", "cntd:Receipt:qk"],
                "encodings": {"text": ["[ds].[count:Receipt:qk]"]}
            }),
            json!({}),
            json!({}),
        ))
        .unwrap();
        let query = &output["visuals"][0]["query"];
        assert_eq!(
            query["group_by"],
            json!([expression("field_ref", "Customer", "")])
        );
        assert_eq!(query["select"].as_array().unwrap().len(), 3);
        assert_eq!(query["select"][0]["aggregation"], "count");
        assert_eq!(query["select"][1]["aggregation"], "count_distinct");
        assert_eq!(query["select"][1]["alias"], "Receipt__count_distinct");
        let bindings = &output["presentation_pages"][0]["visuals"][0]["bindings"];
        assert_eq!(bindings[1]["field_name"], "Receipt");
        assert_eq!(bindings[1]["aggregation"], "count_distinct");
    }

    #[test]
    fn single_dimension_sort_requires_a_matching_projected_measure() {
        let mut attrs = json!({
            "rows": ["none:Region:nk"],
            "encodings": {"text": ["sum:Sales:qk"]},
            "sorts": [{"kind": "shelf", "direction": "DESC", "column": "[ds].[none:Area:nk]",
                       "using": "[ds].[sum:Sales:qk]"}]
        });
        let sorted = |attrs: &Value| {
            compile(&request(attrs.clone(), json!({}), json!({}))).unwrap()["visuals"][0]["query"]
                ["sort_by"]
                .clone()
        };
        assert_eq!(
            sorted(&attrs),
            json!([{
                "expression": expression("measure_ref", "Sales", ""), "direction": "desc"
            }])
        );
        for target in [
            "[ds].[avg:Sales:qk]",
            "[other].[sum:Sales:qk]",
            "[ds].[sum:Missing:qk]",
        ] {
            attrs["sorts"][0]["using"] = json!(target);
            assert_eq!(sorted(&attrs), json!([]));
        }
        attrs["sorts"][0]["using"] = json!("[ds].[sum:Sales:qk]");
        attrs["rows"] = json!(["none:Region:nk", "none:City:nk"]);
        assert_eq!(sorted(&attrs), json!([]));
    }

    #[test]
    fn relative_dates_and_layout_normalization() {
        let output = compile(&request(
            json!({"rows": ["[ds].[none:Region:nk]"], "datasources": ["ds"]}),
            json!({"x": 50000, "w": 100000, "h": 100000, "name": "Sheet", "z_order": "2"}),
            json!({"relative_date": {"period": "MONTH", "first_period": -1, "last_period": "0"}, "filter_kind": "relative_date"}),
        ))
        .unwrap();
        let visual = &output["visuals"][0];
        assert_eq!(visual["geometry"]["x"], json!(640.0));
        assert_eq!(visual["geometry"]["height"], json!(720.0));
        assert_eq!(visual["geometry"]["z_index"], json!(2));
        let (year, month, _) = from_ordinal(739_000).unwrap();
        let values = &visual["query"]["filters"][0]["values"];
        let expected_start = if month == 1 {
            format!("{:04}-12-01", year - 1)
        } else {
            format!("{year:04}-{:02}-01", month - 1)
        };
        assert_eq!(values[0][1], json!(expected_start));
        assert_eq!(output["capabilities"][3]["status"], "supported");
    }

    #[test]
    fn ordinal_round_trip_and_bounds() {
        for ordinal in [1, 59, 60, 365, 366, 730_120, 739_000, MAX_ORDINAL] {
            let (year, month, day) = from_ordinal(ordinal).unwrap();
            assert_eq!(to_ordinal(year, month, day).unwrap(), ordinal);
        }
        assert_eq!(iso(1).unwrap(), "0001-01-01");
        assert_eq!(iso(MAX_ORDINAL).unwrap(), "9999-12-31");
        assert!(shift_period(MAX_ORDINAL, "day", 1).is_err());
        assert!(shift_period(1, "year", -1).is_err());
        assert!(from_ordinal(0).is_err());
    }

    #[test]
    fn rejects_unsupported_coercions_and_shapes() {
        assert!(compile(&request(json!({}), json!({"x": [1]}), json!({}))).is_err());
        assert!(compile(&request(json!({"title": ["x"]}), json!({}), json!({}))).is_err());
        let mut bad = request(json!({}), json!({}), json!({}));
        bad["extra"] = json!(1);
        assert!(compile(&bad).is_err());
        let mut bad = request(json!({}), json!({}), json!({}));
        bad["worksheets"][0]["filters"] = json!([5]);
        assert!(compile(&bad).is_err());
    }

    #[test]
    fn visual_format_requires_one_unambiguous_translated_measure_format() {
        let compiled = |columns: Value, formats: Value| {
            let mut value = request(
                json!({"rows": ["[ds].[none:Region:nk]"], "columns": columns, "datasources": ["ds"]}),
                json!({}),
                json!({}),
            );
            value["model"]["metrics"] = json!([
                {"name": "Sales", "aggregation": "sum", "entity": "ds"},
                {"name": "Cost", "aggregation": "sum", "entity": "ds"},
                {"name": "Rows", "aggregation": "count", "entity": "ds"},
                {"name": "Foreign", "aggregation": "sum", "entity": "other"},
            ]);
            let fields: Vec<Value> = formats
                .as_object()
                .unwrap()
                .iter()
                .map(|(name, pattern)| {
                    json!({
                        "name": format!("[{name}]"),
                        "attributes": tagged(json!({"default-format": pattern})),
                        "unnamed": [],
                    })
                })
                .collect();
            value["datasources"][0]["fields"] = json!(fields);
            compile(&value).unwrap()["visuals"][0]["format_string"].clone()
        };
        let currency = json!("c\"$\"#,##0.00");
        assert_eq!(
            compiled(json!(["[ds].[sum:Sales:qk]"]), json!({"Sales": currency})),
            json!("\"$\"#,##0.00")
        );
        assert_eq!(
            compiled(json!(["[ds].[avg:Sales:qk]"]), json!({"Sales": "p0.0%"})),
            json!("0.0%")
        );
        assert_eq!(
            compiled(
                json!(["[ds].[sum:Sales:qk]", "[ds].[sum:Cost:qk]"]),
                json!({"Sales": "n#,##0", "Cost": "n#,##0"})
            ),
            json!("#,##0")
        );
        for (columns, formats) in [
            (
                json!(["[ds].[sum:Sales:qk]", "[ds].[sum:Cost:qk]"]),
                json!({"Sales": currency, "Cost": "p0%"}),
            ),
            (
                json!(["[ds].[sum:Sales:qk]", "[ds].[sum:Cost:qk]"]),
                json!({"Sales": currency, "Cost": null}),
            ),
            (json!(["[ds].[cnt:Sales:qk]"]), json!({"Sales": currency})),
            (json!(["[ds].[sum:Rows:qk]"]), json!({"Rows": "n#,##0"})),
            (
                json!(["[ds].[sum:Foreign:qk]"]),
                json!({"Foreign": "n#,##0"}),
            ),
            (json!(["[ds].[sum:Sales:qk]"]), json!({"Sales": "*00000"})),
            (json!(["[ds].[sum:Sales:qk]"]), json!({"Sales": "C1033%"})),
            (
                json!(["[ds].[sum:Sales:qk]"]),
                json!({"Sales": "*yyyy-mm-dd"}),
            ),
        ] {
            assert_eq!(compiled(columns, formats.clone()), Value::Null, "{formats}");
        }
    }

    #[test]
    fn roles_dedupe_and_axis_levels() {
        let mut roles = Roles::new();
        add_role(&mut roles, "x_axis", "field:A".into());
        add_role(&mut roles, "x_axis", "field:A".into());
        add_role(&mut roles, "x_axis", "field:B".into());
        add_role(&mut roles, "y_axis", "field:A".into());
        assert_eq!(roles.len(), 3);
        assert_eq!(roles[1].0, "x_axis_2");
        assert_eq!(role_family("x_axis_2"), "x_axis");
        assert_eq!(role_family("lower_bound"), "lower_bound");
        assert!(belongs(
            &["A".into(), "C".into()],
            &["A".into(), "B".into(), "C".into()]
        ));
        assert!(!belongs(
            &["C".into(), "A".into()],
            &["A".into(), "B".into(), "C".into()]
        ));
    }
}
