use crate::py::{self, EMPTY, EMPTY_LIST, EMPTY_MAP, Int, Py, as_list, fold, lower, strip, upper};
use crate::text::{self, display_title, logical, parameter_text};
use crate::{PROTOCOL, Result, format};
use charts::Sheet;
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};

#[cfg(test)]
mod chart_tests;
mod charts;
#[cfg(test)]
mod value_tests;

const MAX_ITEMS: usize = 65_536;
const MAX_WORK: usize = 20_000_000;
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
const FORECAST_COLUMNS: [(&str, &str); 3] = [
    ("color", "field:Forecast Indicator"),
    ("lower_bound", "field:Forecast Lower"),
    ("upper_bound", "field:Forecast Upper"),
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
const AGGREGATED_FILTER: &str = "filters on an aggregated value are not applied";
const PILL_AGGREGATION: &str =
    "sheets that aggregate a value in a way that cannot be calculated here are not shown";
const PILL_TABLE_CALCULATION: &str =
    "sheets that apply a quick table calculation to a value are not shown";
const PILL_LOD: &str =
    "sheets that add up a level of detail calculation finer than the sheet are not shown";
const PILL_ROWS: &str =
    "sheets that show the values of every row without adding them are not shown";
const PILL_DATE_LEVEL: &str =
    "sheets that group dates by weekday, hour, minute or second are not shown";
const UNREAD_CALCULATION: &str =
    "sheets that use a calculation that cannot be read exactly are not shown";
const DATE_LEVELS: [&str; 9] = ["hr", "mi", "qy", "sc", "thr", "tmi", "tsc", "wd", "wy"];
const LISTED_MEASURES: &str = "sheets whose list of measures cannot be read exactly are not shown";
const UNDATED_FORECAST: &str = "forecasts whose axis is not a date are not shown";
const BLENDED_DIMENSION: &str =
    "sheets that show a field of a blended source without adding it up are not shown";
const BLENDED_MEASURE: &str =
    "sheets whose blended value cannot be calculated in its own source are not shown";
const BLENDED_LINK: &str =
    "sheets linked to a blended source by a field that is not in the view are not shown";
const BLENDED_UNLINKED: &str =
    "sheets that share no usable field with their blended source are not shown";
const BLENDED_FILTER: &str =
    "sheets whose filters cannot be applied to their blended sources are not shown";
const WHOLE_VIEW_FUNCTIONS: [&str; 22] = [
    "ATTR",
    "COLLECT",
    "CORR",
    "COVAR",
    "COVARP",
    "FIRST",
    "INDEX",
    "LAST",
    "LOOKUP",
    "MEDIAN",
    "PERCENTILE",
    "PREVIOUS_VALUE",
    "RANK",
    "RANK_DENSE",
    "RANK_MODIFIED",
    "RANK_PERCENTILE",
    "RANK_UNIQUE",
    "SIZE",
    "STDEV",
    "STDEVP",
    "TOTAL",
    "VAR",
];
const WHOLE_VIEW_PREFIXES: [&str; 5] = ["MODEL_", "RUNNING_", "SCRIPT_", "VARP", "WINDOW_"];
const QUANTITATIVE: [&str; 5] = [":qk", "sum:", "avg:", "min:", "max:"];
const LIMITS: [&str; 3] = [
    "Tableau formula execution does not occur in the RenderPlan.",
    "Manual or unsupported capabilities require a downstream adapter.",
    "The plan carries no row data nor executable connections.",
];

const DEFAULT_PAGE: (f64, f64) = (1280.0, 720.0);
const UNMIGRATED_ZONES: [(&str, &str); 3] = [
    (
        "bitmap",
        "dashboard images whose file is missing from the workbook or cannot be read are not shown",
    ),
    ("web", "web pages on dashboards are not migrated"),
    ("flipboard", "stories are not migrated"),
];
const STORY_POINT: &str = "::point_";
const STORY_CHANGES: &str =
    "story points open without the filters, parameter values and text saved in them";
const FILTER_ACTION: &str = "filter actions that open another sheet are not migrated";
const HIGHLIGHT_ACTION: &str =
    "highlight actions are only migrated for one shared field between bar, column and table sheets";
const HOVER_ACTION: &str = "actions that run on hover are not migrated";
const CLICKED_ACTION: &str = "actions that run on hover run on click instead";
const URL_ACTION: &str =
    "URL actions whose link or fields cannot be filled exactly are not migrated";
const PARAMETER_ACTION: &str =
    "parameter actions whose value cannot be read from the selected mark are not migrated";
const SET_ACTION: &str =
    "set actions whose members cannot be read from the selected mark are not migrated";
const NAVIGATION_ACTION: &str = "go-to-sheet actions without a migrated page are not migrated";
const BUTTON_TARGET: &str = "buttons that open a sheet without a migrated page are not migrated";
const BUTTON_ACTION: &str = "buttons that do not open another sheet are not migrated";
const UNKNOWN_ACTION: &str = "Unknown Tableau action semantics";
const UNPLACED_ACTION: &str =
    "actions whose source sheet is not on a migrated page are not migrated";
const SELECTABLE_KINDS: [&str; 14] = [
    "area",
    "bar",
    "circle_view",
    "column",
    "line",
    "map",
    "percent_stacked_area",
    "percent_stacked_bar",
    "percent_stacked_column",
    "scatter",
    "stacked_area",
    "stacked_bar",
    "stacked_column",
    "table",
];
const HIGHLIGHTED_KINDS: [&str; 7] = [
    "bar",
    "column",
    "percent_stacked_bar",
    "percent_stacked_column",
    "stacked_bar",
    "stacked_column",
    "table",
];

type Roles = Vec<(String, String)>;
type Lookup = HashMap<String, String>;
type DrillPath = (String, String, Vec<String>);

fn encoding_role(channel: &str) -> &'static str {
    match channel {
        "color" => "color",
        "geometry" => "shape",
        "label" | "text" => "label",
        "pages" => "play",
        "path" => "series",
        "size" => "size",
        "wedge-size" => "value",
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

fn chart_intent(kind: &str) -> Option<&'static str> {
    const KINDS: [&str; 22] = [
        "box_plot",
        "bullet",
        "circle_view",
        "combo",
        "density",
        "gantt",
        "histogram",
        "lollipop",
        "packed_bubbles",
        "pareto",
        "percent_stacked_area",
        "percent_stacked_bar",
        "percent_stacked_column",
        "polygon",
        "radar",
        "sankey",
        "stacked_area",
        "stacked_bar",
        "stacked_column",
        "sunburst",
        "waterfall",
        "word_cloud",
    ];
    KINDS.into_iter().find(|known| *known == kind)
}

fn intent(kind: &str) -> &'static str {
    if let Some(intent) = chart_intent(kind) {
        return intent;
    }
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
        "image" => "image",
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
        "target_metric" => "target_metric",
        "comparison_metric" => "comparison_metric",
        "path" => "path",
        "play" => "play",
        _ => return None,
    })
}

fn presented_role(kind: &str, family: &str) -> Option<&'static str> {
    match (kind, family) {
        ("table", "detail") => Some("row"),
        (
            "box_plot" | "circle_view" | "density" | "packed_bubbles" | "polygon" | "sankey"
            | "word_cloud",
            "detail",
        ) => Some("detail"),
        _ => field_role(family),
    }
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
    if depth > 48 {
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

#[derive(Clone)]
struct Zone {
    name: Py,
    attrs: Py,
}

#[derive(Clone)]
struct Dashboard {
    name: String,
    title: String,
    source: String,
    is_sheet: bool,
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
    set_parameters: HashSet<String>,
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
        let mut set_parameters = HashSet::new();
        let mut empty_set_parameters = HashSet::new();
        for parameter in items(model, "parameters")? {
            object(parameter, &["name", "is_set", "default"])?;
            let default = string(parameter, "default")?;
            if !["none", "empty", "filled"].contains(&default.as_str()) {
                return Err("parameter default state".into());
            }
            if flag(parameter, "is_set")? {
                let name = string(parameter, "name")?;
                if default == "empty" {
                    empty_set_parameters.insert(name.clone());
                }
                set_parameters.insert(name);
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
                    title: string(item, "name")?,
                    source: string(item, "name")?,
                    is_sheet: false,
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
            set_parameters,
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
    target: Value,
    values: Vec<Value>,
    context: bool,
}

impl Predicate {
    fn field(op: &str, name: &str, values: Vec<Value>) -> Predicate {
        Predicate {
            op: op.to_owned(),
            target: expression("field_ref", name, ""),
            values,
            context: false,
        }
    }

    fn is_aggregate(&self) -> bool {
        self.target["kind"] != "field_ref"
    }

    fn spec(&self) -> Value {
        let mut spec = json!({
            "op": self.op,
            "expression": self.target,
            "values": self.values,
        });
        if self.context {
            spec["context"] = json!(true);
        }
        spec
    }
}

type Projections = HashMap<String, (String, Option<&'static str>)>;

enum Pill {
    Own,
    Aggregated(&'static str),
    Fixed,
    Rows,
    Refused(&'static str),
}

fn pill_operation(prefix: &str) -> Option<&'static str> {
    Some(match prefix {
        "sum" => "sum",
        "avg" => "avg",
        "min" => "min",
        "max" => "max",
        "med" | "median" => "median",
        "cnt" | "count" => "count",
        "cntd" | "ctd" => "count_distinct",
        _ => return None,
    })
}

fn is_statistic(prefix: &str) -> bool {
    matches!(prefix, "std" | "stp" | "var" | "vrp")
        || prefix
            .strip_prefix('p')
            .is_some_and(|rank| !rank.is_empty() && rank.bytes().all(|byte| byte.is_ascii_digit()))
}

#[derive(Default)]
struct Bindings {
    roles: Roles,
    projections: Projections,
    fixed: Vec<String>,
    pills: Vec<(String, String)>,
    listed: Vec<String>,
    totals: Vec<(String, String)>,
    has_every_row: bool,
    unavailable: Option<&'static str>,
}

impl Bindings {
    fn bind(
        &mut self,
        role: &str,
        field: &str,
        mut reference: String,
        aggregation: Option<&'static str>,
        forecast: bool,
    ) -> Result<()> {
        let raw = field
            .rsplit("].[")
            .next()
            .unwrap_or(field)
            .trim_matches(['[', ']']);
        let is_year = aggregation.is_none()
            && raw.split_once(':').is_some_and(|(op, _)| lower(op) == "yr")
            && text::bare_field(raw).is_some()
            && (!forecast
                || self
                    .roles
                    .iter()
                    .any(|(_, r)| r.starts_with("field:") && r != &reference));
        let operation = if is_year { Some("year") } else { aggregation };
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
        self.pills.push((field.to_owned(), reference.clone()));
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
    aggregate_filters: Vec<usize>,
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
            aggregate_filters: Vec::new(),
        }
    }

    fn spec(&self) -> Value {
        json!({
            "from_datasource": self.datasource,
            "select": self.select,
            "filters": self.filters.iter().map(Predicate::spec).collect::<Vec<_>>(),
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
    image: Option<Value>,
    name: String,
    sheet: String,
    kind: String,
    page: String,
    title: String,
    roles: Roles,
    geometry: Geometry,
    query: Option<Query>,
    map_style: Option<&'static str>,
    connect_by: Option<String>,
    is_horizontal: bool,
    has_second_axis: bool,
    custom_spec: Option<Value>,
    forecast: Option<Value>,
    liveness: &'static str,
    format: Option<String>,
    role_formats: BTreeMap<String, String>,
    role_labels: BTreeMap<String, String>,
    unavailable: Option<&'static str>,
}

impl Visual {
    fn spec(&self) -> Result<Value> {
        let mut roles = Map::new();
        for (role, reference) in &self.roles {
            roles.insert(role.clone(), json!(reference));
        }
        let mut spec = json!({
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
        });
        if let Some(image) = &self.image {
            spec["image"] = image.clone();
        }
        if let Some(style) = self.map_style {
            spec["map_style"] = json!(style);
        }
        if let Some(field) = &self.connect_by {
            spec["connect_by"] = json!(field);
        }
        if self.is_horizontal {
            spec["horizontal"] = json!(true);
        }
        if self.has_second_axis {
            spec["second_axis"] = json!({"show": true});
        }
        if let Some(custom) = &self.custom_spec {
            spec["custom_spec"] = custom.clone();
        }
        if !self.role_formats.is_empty() {
            spec["role_formats"] = json!(self.role_formats);
        }
        if !self.role_labels.is_empty() {
            spec["role_labels"] = json!(self.role_labels);
        }
        Ok(spec)
    }
}

struct Rule {
    id: String,
    source: String,
    targets: Vec<String>,
    behavior: &'static str,
    field: String,
}

type Outcome = Option<&'static str>;

#[derive(Default)]
struct PageActions {
    rules: Vec<Rule>,
    interactions: Vec<Value>,
    outcomes: Vec<(usize, Outcome)>,
}

struct BoundAction {
    kind: &'static str,
    data_role: String,
    target: Option<String>,
    values: Vec<Value>,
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
    actions: HashMap<usize, Outcome>,
    pages: HashSet<String>,
}

impl Output {
    fn add_actions(&mut self, actions: PageActions) {
        self.interactions.extend(actions.interactions);
        for (index, outcome) in actions.outcomes {
            let known = self.actions.entry(index).or_default();
            *known = known.or(outcome);
        }
    }
}

fn bar_kind(roles: &Roles) -> &'static str {
    let is_vertical = roles.iter().any(|(role, reference)| {
        role_family(role) == "y_axis" && reference.starts_with("measure:")
    });
    if is_vertical { "column" } else { "bar" }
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

fn listed_value(bucket: &str) -> Option<Value> {
    if bucket == "%null%" {
        return Some(json!(["null", null]));
    }
    if bucket == "true" || bucket == "false" {
        return Some(json!(["boolean", bucket == "true"]));
    }
    let quoted = bucket
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'));
    if let Some(quoted) = quoted {
        return Some(json!(["string", quoted.replace("\\\"", "\"")]));
    }
    let digits = bucket.strip_prefix('-').unwrap_or(bucket);
    let is_plain = !digits.is_empty()
        && digits.len() <= 15
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && (digits.len() == 1 || !digits.starts_with('0'));
    is_plain.then(|| json!(["integer", bucket]))
}

fn short_number(raw: &str) -> String {
    let is_long = raw.len() > 17
        && raw.contains('.')
        && raw
            .trim_start_matches('-')
            .chars()
            .all(|item| item.is_ascii_digit() || item == '.');
    raw.parse::<f64>()
        .ok()
        .filter(|value| is_long && (1e-4..1e15).contains(&value.abs()))
        .map_or_else(|| raw.to_owned(), |value| format!("{value:?}"))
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
                let raw = parameter.attrs.attr("value").or(&EMPTY).text()?;
                let raw = strip(&raw);
                raw.strip_prefix('"')
                    .and_then(|quoted| quoted.strip_suffix('"'))
                    .map_or_else(|| short_number(raw), str::to_owned)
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

    fn caption(&self, datasource: &str, name: &str) -> Option<String> {
        if fold(strip(datasource)) == "parameters" {
            return self.parameter_display.get(name).cloned();
        }
        let captions = self.field_display.get(datasource);
        if let Some(caption) = captions.and_then(|captions| captions.get(name)) {
            return Some(caption.clone());
        }
        let mut found = HashSet::new();
        for captions in self.field_display.values() {
            found.extend(captions.get(name));
        }
        (found.len() == 1).then(|| found.into_iter().next().cloned())?
    }

    fn shown_name(&self, datasource: &str, reference: &str, name: &str) -> String {
        if reference.starts_with("parameter:") {
            return self.caption("Parameters", name).unwrap_or(name.to_owned());
        }
        let (source, name) = self
            .field_names
            .iter()
            .find_map(|(source, _)| {
                let rest = name.strip_prefix(source.as_str())?.strip_prefix('.')?;
                (!source.is_empty()).then_some((source.as_str(), rest))
            })
            .unwrap_or((datasource, name));
        self.caption(source, name).unwrap_or(name.to_owned())
    }

    fn fields(&self, datasource: &str) -> Option<&Lookup> {
        self.field_names
            .iter()
            .find(|(name, _)| name == datasource)
            .map(|(_, lookup)| lookup)
    }
}

const FORMAT_KINDS: [&str; 31] = [
    "area",
    "bar",
    "card",
    "circle_view",
    "column",
    "combo",
    "decomposition_tree",
    "density",
    "donut",
    "kpi",
    "line",
    "lollipop",
    "map",
    "matrix",
    "percent_stacked_area",
    "percent_stacked_bar",
    "percent_stacked_column",
    "pie",
    "polygon",
    "radar",
    "ribbon",
    "sankey",
    "scatter",
    "stacked_area",
    "stacked_bar",
    "stacked_column",
    "sunburst",
    "table",
    "treemap",
    "waterfall",
    "word_cloud",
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

fn unique_name(taken: &mut HashSet<String>, base: String, id: Option<&str>) -> String {
    let key = strip(&base).to_owned();
    if taken.insert(key.clone()) {
        return base;
    }
    let mut name = format!("{key}::{}", id.map_or("1", strip));
    let mut index = 1;
    while !taken.insert(name.clone()) {
        index += 1;
        name = format!("{key}::{index}");
    }
    name
}

struct Compiler<'a> {
    request: &'a Request,
    lookups: Lookups,
    formats: HashMap<String, HashMap<String, Option<String>>>,
    by_name: HashMap<&'a str, usize>,
    pages: Vec<Dashboard>,
    page_ids: HashMap<String, String>,
    parameter_names: HashSet<String>,
    default_datasource: Option<String>,
    work: Cell<usize>,
}

const YEAR: &str = "year";
const YEAR_FORMAT: &str = "0";

fn operation_label(operation: Option<&str>) -> &'static str {
    match operation {
        Some("avg") => "Avg. ",
        Some("count") => "Count of ",
        Some("count_distinct") => "Distinct count of ",
        Some("max") => "Max. ",
        Some("median") => "Median ",
        Some("min") => "Min. ",
        Some("sum") => "Sum of ",
        Some(YEAR) => "Year of ",
        _ => "",
    }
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
        let pages = story_pages(request)?;
        let mut taken = HashSet::new();
        let mut page_ids: HashMap<String, String> = request
            .worksheets
            .iter()
            .map(|worksheet| {
                let id = unique_name(&mut taken, worksheet.name.clone(), None);
                (worksheet.name.clone(), id)
            })
            .collect();
        for page in &pages {
            let shown = page
                .name
                .split_once(STORY_POINT)
                .map_or(page.name.as_str(), |(story, _)| story);
            page_ids
                .entry(shown.to_owned())
                .or_insert_with(|| page.name.clone());
        }
        Ok(Compiler {
            request,
            lookups: Lookups::build(request)?,
            formats: field_formats(request),
            by_name,
            pages,
            page_ids,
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
            let owner = self.request.entities.get(clean);
            if owner.is_some_and(|owner| !owner.is_empty() && owner != ds)
                && self
                    .lookups
                    .fields(ds)
                    .is_some_and(|fields| fields.contains_key(clean))
            {
                return None;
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
        attrs: &Py,
    ) -> (Option<String>, BTreeMap<String, String>) {
        let mut by_role = BTreeMap::new();
        if !FORMAT_KINDS.contains(&kind) {
            return (None, by_role);
        }
        let formats = self.formats.get(datasource.unwrap_or(""));
        let shown = self.sheet_formats(attrs, datasource);
        let discrete = self.discrete_encodings(attrs, datasource);
        let mut found = HashSet::new();
        let mut quantities = HashSet::new();
        let mut formatted = HashSet::new();
        for (role, reference) in roles {
            let family = role_family(role);
            if presented_role(kind, family).is_none() {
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
            let own = (!counted)
                .then(|| formats.and_then(|formats| formats.get(&key)))
                .flatten();
            let sheet = shown.get(&(source.to_owned(), aggregation));
            if sheet.is_none() && !matches!(own, Some(Some(_))) && discrete.contains(source) {
                continue;
            }
            if let Some(Some(pattern)) = sheet.or(own) {
                found.insert(pattern.as_str());
                formatted.insert((key.clone(), aggregation));
                by_role.insert(reference.clone(), pattern.clone());
            }
            quantities.insert((key, aggregation));
        }
        if quantities.len() < 2 {
            by_role.clear();
        }
        if found.len() != 1 || quantities != formatted {
            return (None, by_role);
        }
        (found.into_iter().next().map(str::to_owned), by_role)
    }

    fn role_labels(
        &self,
        roles: &Roles,
        projections: &Projections,
        datasource: Option<&str>,
    ) -> BTreeMap<String, String> {
        roles
            .iter()
            .filter_map(|(_, reference)| {
                let (_, name) = reference.split_once(':')?;
                let (source, operation) = projections
                    .get(reference)
                    .map_or((name, None), |(source, operation)| {
                        (source.as_str(), *operation)
                    });
                let shown = self
                    .lookups
                    .shown_name(datasource.unwrap_or(""), reference, source);
                let label = if source == name && operation != Some(YEAR) {
                    shown
                } else {
                    format!("{}{shown}", operation_label(operation))
                };
                (label != name && !label.is_empty()).then(|| (reference.clone(), label))
            })
            .collect()
    }

    fn code_formats(
        &self,
        roles: &Roles,
        projections: &Projections,
        datasource: Option<&str>,
    ) -> BTreeMap<String, String> {
        roles
            .iter()
            .filter_map(|(_, reference)| {
                let name = reference.strip_prefix("field:")?;
                let (source, operation) = projections
                    .get(reference)
                    .map_or((name, None), |(source, operation)| {
                        (source.as_str(), *operation)
                    });
                if operation == Some(YEAR) {
                    return Some((reference.clone(), YEAR_FORMAT.to_owned()));
                }
                let field = self.source_field(datasource?, source)?;
                let raw = field.attr("default-format").text().ok()?;
                let digits = raw.strip_prefix('*')?;
                (operation.is_none()
                    && !digits.is_empty()
                    && digits.len() <= 16
                    && digits.bytes().all(|item| item == b'0'))
                .then(|| (reference.clone(), digits.to_owned()))
            })
            .collect()
    }

    fn pill_reference(&self, pill: &str, datasource: Option<&str>) -> String {
        let name = logical(pill);
        let resolved = datasource
            .and_then(|name| self.lookups.fields(name))
            .and_then(|lookup| lookup.get(&name));
        self.neutral_ref(resolved.unwrap_or(&name), datasource)
    }

    fn pill_name(&self, pill: &str, datasource: Option<&str>) -> String {
        self.pill_reference(pill, datasource)
            .split_once(':')
            .map_or("", |(_, name)| name)
            .to_owned()
    }

    fn discrete_encodings(&self, attrs: &Py, datasource: Option<&str>) -> HashSet<String> {
        let Py::Map(pairs) = attrs.attr("encodings") else {
            return HashSet::new();
        };
        pairs
            .iter()
            .filter_map(|(_, fields)| as_list(fields).ok())
            .flatten()
            .filter(|pill| {
                let kind = pill.trim_end_matches(']').rsplit(':').next();
                matches!(kind.map(lower).as_deref(), Some("nk" | "ok"))
            })
            .map(|pill| self.pill_name(&pill, datasource))
            .collect()
    }

    fn sheet_formats(
        &self,
        attrs: &Py,
        datasource: Option<&str>,
    ) -> HashMap<(String, &'static str), Option<String>> {
        let Py::List(entries) = attrs.attr("formats") else {
            return HashMap::new();
        };
        let mut result = HashMap::new();
        for entry in entries {
            let (Ok(field), Ok(raw)) = (entry.attr("field").text(), entry.attr("format").text())
            else {
                continue;
            };
            let Some((source, pill)) = field.rsplit_once("].[") else {
                continue;
            };
            if datasource.is_some_and(|name| name != source.trim_matches(['[', ']'])) {
                continue;
            }
            let prefix = pill.split_once(':').map(|(op, _)| lower(op));
            let is_shown = prefix
                .as_deref()
                .is_some_and(|prefix| prefix == "usr" || pill_operation(prefix).is_some());
            if !is_shown {
                continue;
            }
            let name = self.pill_name(&field, datasource);
            let operation = match self.pill(&field, &self.pill_reference(&field, datasource), false)
            {
                Pill::Aggregated(operation) => operation,
                _ => "",
            };
            result.insert((name, operation), format::tableau(&raw));
        }
        result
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
        let end = shift_period(start, &period, last.checked_add(1).ok_or("overflow")?)?;
        Ok(Some((iso(lower_bound)?, iso(end)?)))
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

    fn measure_names_pills(
        &self,
        filter: &SourceFilter,
        datasource: Option<&str>,
    ) -> Result<Vec<(String, String)>> {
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
        let fields = datasource.and_then(|name| self.lookups.fields(name));
        let mut pills = Vec::with_capacity(values.len());
        for value in values {
            let pill = value.text()?;
            let name = lookup_field(fields, &logical(&pill));
            let reference = self.neutral_ref(&name, datasource);
            let is_exact = match self.pill(&pill, &reference, false) {
                Pill::Own | Pill::Fixed => reference.starts_with("measure:"),
                Pill::Aggregated(_) => {
                    reference.starts_with("measure:")
                        || fields.is_some_and(|fields| fields.values().any(|known| *known == name))
                }
                Pill::Rows | Pill::Refused(_) => false,
            };
            if is_exact {
                pills.push((pill, reference));
            }
        }
        Ok(pills)
    }

    fn hand_order(attrs: &Py) -> Result<Vec<String>> {
        let Py::List(sorts) = attrs.attr("sorts") else {
            return Ok(Vec::new());
        };
        for sort in sorts {
            let column = sort.attr("column").or(&EMPTY).text()?;
            if !matches!(sort.attr("kind"), Py::Str(kind) if kind == "manual")
                || logical(&column) != "Measure Names"
            {
                continue;
            }
            let mut order: Vec<String> = as_list(sort.attr("values"))?
                .iter()
                .map(|value| instance(&value.replace('"', "")).to_owned())
                .collect();
            if lower(strip(&sort.attr("direction").or(&EMPTY).text()?)) == "desc" {
                order.reverse();
            }
            return Ok(order);
        }
        Ok(Vec::new())
    }

    fn shows_measure_values(attrs: &Py) -> Result<bool> {
        let mut pills = as_list(attrs.attr("rows"))?;
        pills.extend(as_list(attrs.attr("columns"))?);
        if let Py::Map(channels) = attrs.attr("encodings") {
            for (_, fields) in channels {
                pills.extend(as_list(fields)?);
            }
        }
        Ok(pills
            .iter()
            .any(|pill| matches!(logical(pill).as_str(), "Multiple Values" | "Measure Values")))
    }

    fn shows_measures_as_text(&self, attrs: &Py) -> Result<bool> {
        let is_virtual = |field: &String, names: &[&str]| names.contains(&logical(field).as_str());
        let mut shelves = as_list(attrs.attr("rows"))?;
        shelves.extend(as_list(attrs.attr("columns"))?);
        let Py::Map(pairs) = attrs.attr("encodings") else {
            return Ok(false);
        };
        let mut has_values = false;
        for (channel, fields) in pairs {
            let channel = lower(&channel.text()?);
            let fields = as_list(fields)?;
            if channel == "size" && !fields.is_empty() {
                return Ok(false);
            }
            has_values |= ["label", "text"].contains(&channel.as_str())
                && fields
                    .iter()
                    .any(|field| is_virtual(field, &["Measure Values", "Multiple Values"]));
        }
        let is_quantitative = |field: &String| {
            let lowered = lower(field);
            is_virtual(field, &["Measure Values", "Multiple Values"])
                || QUANTITATIVE.iter().any(|marker| lowered.contains(marker))
        };
        Ok(has_values
            && !self.has_virtual_encoding(attrs, "Measure Names")?
            && shelves
                .iter()
                .any(|field| is_virtual(field, &["Measure Names"]))
            && !shelves.iter().any(is_quantitative))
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

    fn lowered_filters(&self) -> Result<HashSet<usize>> {
        let mut lowered = HashSet::new();
        for worksheet in &self.request.worksheets {
            let mut has_aggregates = false;
            for index in &worksheet.filters {
                has_aggregates |= is_aggregate_filter(&self.request.filters[*index])?;
            }
            if !has_aggregates {
                continue;
            }
            let forecast = worksheet.forecast.as_ref();
            let datasource = self.worksheet_datasource(&worksheet.attrs)?;
            let Sheet {
                chart, bindings, ..
            } = self.sheet(
                &worksheet.attrs,
                &worksheet.mark,
                &worksheet.filters,
                datasource.as_deref(),
                forecast,
            )?;
            if let Some(query) =
                self.visual_query(&chart.attrs, &bindings, &worksheet.filters, forecast)?
            {
                lowered.extend(query.aggregate_filters);
            }
        }
        Ok(lowered)
    }

    fn aggregate_conditions(&self, visual: &Visual) -> Vec<Value> {
        let Some(query) = &visual.query else {
            return Vec::new();
        };
        query
            .filters
            .iter()
            .enumerate()
            .filter(|(_, predicate)| predicate.is_aggregate())
            .map(|(index, predicate)| {
                let target = &predicate.target;
                let text = |value: &Value| value.as_str().unwrap_or("").to_owned();
                let (name, field) = if target["kind"] == "agg" {
                    let name = text(&target["children"][0]["name"]);
                    let function = text(&target["name"]);
                    let field = format!("aggregate:{function}:{}.{name}", query.datasource);
                    (name, field)
                } else {
                    let name = text(&target["name"]);
                    let entity = self.request.entities.get(&name).map_or("", String::as_str);
                    let field = format!("measure:{entity}.{name}");
                    (name, field)
                };
                json!({
                    "filter_id": format!("{}::filter_{index}", visual.name),
                    "name": name,
                    "target_field": field,
                    "operator": match predicate.op.as_str() {
                        "gte" => "greater_than_or_equals",
                        "lte" => "less_than_or_equals",
                        operator => operator,
                    },
                    "values": predicate.values,
                    "scope": "visual",
                    "target_visual_ids": [visual.name],
                    "is_interactive_slicer": false,
                })
            })
            .collect()
    }

    fn capabilities(&self, output: &Output) -> Result<Vec<Capability>> {
        let request = self.request;
        let mut bound = HashSet::new();
        for worksheet in &request.worksheets {
            if self.lists_every_measure(&worksheet.attrs, &worksheet.filters)? {
                bound.extend(
                    worksheet
                        .filters
                        .iter()
                        .copied()
                        .filter(|index| logical(&request.filters[*index].name) == "Measure Names"),
                );
            }
            if self.has_virtual_encoding(&worksheet.attrs, "Measure Names")?
                || self.shows_measures_as_text(&worksheet.attrs)?
            {
                let datasource = self.worksheet_datasource(&worksheet.attrs)?;
                for index in &worksheet.filters {
                    let filter = &request.filters[*index];
                    let shown = self
                        .measure_names_pills(filter, datasource.as_deref())?
                        .len();
                    if shown > 0
                        && matches!(filter.attrs.attr("values"), Py::List(values) if values.len() == shown)
                    {
                        bound.insert(*index);
                    }
                }
            }
        }
        let lowered = self.lowered_filters()?;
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
            let points = story_points(dashboard);
            let mut has_every_sheet = !points.is_empty();
            for point in &points {
                let sheet = point.attr("sheet").or(&EMPTY).text()?;
                has_every_sheet &= sheet.is_empty() || self.page_ids.contains_key(&sheet);
            }
            if points
                .iter()
                .any(|point| point.attr("has_changes").truthy())
            {
                emit(
                    "dashboard",
                    &dashboard.name,
                    "unsupported",
                    STORY_CHANGES.to_owned(),
                );
            }
            let mut lost_buttons = Vec::new();
            for zone in &dashboard.zones {
                let button = zone.attrs.attr("button");
                if !button.is_map() || self.button_page(zone, &output.pages)?.is_some() {
                    continue;
                }
                let reason = if button.attr("opens_sheet").truthy() {
                    BUTTON_TARGET
                } else {
                    BUTTON_ACTION
                };
                if !lost_buttons.contains(&reason) {
                    lost_buttons.push(reason);
                    emit(
                        "dashboard",
                        &dashboard.name,
                        "unsupported",
                        reason.to_owned(),
                    );
                }
            }
            for (kind, reason) in UNMIGRATED_ZONES {
                for zone in &dashboard.zones {
                    let image = zone.attrs.attr("dashboard_image");
                    let migrated = match kind {
                        "bitmap" => image.attr("sha256").truthy(),
                        "web" => image.attr("href").truthy(),
                        "flipboard" => has_every_sheet,
                        _ => false,
                    };
                    if zone_kind(zone)? == kind && !migrated {
                        emit(
                            "dashboard",
                            &dashboard.name,
                            "unsupported",
                            reason.to_owned(),
                        );
                        break;
                    }
                }
            }
        }
        for worksheet in &request.worksheets {
            emit("worksheet", &worksheet.name, "supported", String::new());
        }
        let is_forecast = |sheet: &str| {
            request.worksheets.iter().any(|worksheet| {
                let forecast = worksheet.forecast.as_ref();
                worksheet.name == sheet
                    && forecast.is_some_and(|attrs| attrs.attr("enabled").truthy())
            })
        };
        let mut hidden = HashSet::new();
        for visual in &output.visuals {
            let is_plain = visual.query.is_some() && visual.forecast.is_none();
            let lost = (is_plain && is_forecast(&visual.sheet)).then_some(UNDATED_FORECAST);
            if let Some(reason) = visual.unavailable.or(lost)
                && hidden.insert((visual.sheet.as_str(), reason))
            {
                emit("worksheet", &visual.sheet, "unsupported", reason.to_owned());
            }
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
            let (status, reason) = if bound.contains(&index) || lowered.contains(&index) {
                ("supported", String::new())
            } else if is_aggregate_filter(filter)? && attrs.attr("operator").truthy() {
                ("unsupported", AGGREGATED_FILTER.to_owned())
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
        for (index, action) in request.actions.iter().enumerate() {
            let label = action_label(action)?;
            let outcome = output.actions.get(&index).copied();
            match outcome.unwrap_or(Some(UNPLACED_ACTION)) {
                Some(reason) => emit("action", &label, "unsupported", reason.to_owned()),
                None => emit("action", &label, "supported", String::new()),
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
        let mut bindings = Bindings {
            unavailable: self.blend_reason(attrs, filters, datasource)?,
            ..Bindings::default()
        };
        let fields = datasource.and_then(|ds| self.lookups.fields(ds));
        let reference = |name: &str| {
            let resolved = fields.and_then(|lookup| lookup.get(name));
            self.neutral_ref(resolved.map_or(name, String::as_str), datasource)
        };
        let enabled = forecast.is_some_and(|attrs| attrs.attr("enabled").truthy());
        bindings.totals = self.share_totals(attrs, filters)?;
        bindings.has_every_row = attrs.attr("disaggregated").truthy();
        let lists_every_measure = self.lists_every_measure(attrs, filters)?;
        let mut measures = Vec::new();
        if lists_every_measure {
            measures = self.listed_measures(attrs, filters, datasource)?;
        } else {
            for index in filters {
                measures
                    .extend(self.measure_names_pills(&self.request.filters[*index], datasource)?);
            }
        }
        let order = Self::hand_order(attrs)?;
        if !order.is_empty() {
            self.spend(measures.len() * order.len())?;
            measures.sort_by_key(|(pill, _)| {
                let name = instance(pill);
                order
                    .iter()
                    .position(|known| known == name)
                    .unwrap_or(order.len())
            });
        }
        let mut value_axis = None;
        for (key, role) in BINDING_SOURCES {
            for field in as_list(attrs.attr(key))? {
                let name = logical(&field);
                if matches!(name.as_str(), "Multiple Values" | "Measure Values")
                    && matches!(key, "columns" | "rows")
                {
                    value_axis = Some(role);
                }
                if !VIRTUAL.contains(&name.as_str()) {
                    self.spend(bindings.roles.len() + 1)?;
                    let reference = reference(&name);
                    self.bind_pill(&mut bindings, role, &field, reference, datasource, enabled)?;
                }
            }
        }
        if let Py::Map(pairs) = attrs.attr("encodings") {
            for (encoding, fields) in pairs {
                let role = encoding_role(&lower(&encoding.text()?));
                for field in as_list(fields)? {
                    let name = logical(&field);
                    self.spend(bindings.roles.len() + 1)?;
                    if role == "play" {
                        let page = reference(&name);
                        let is_bound = bindings.roles.iter().any(|(_, known)| *known == page);
                        if VIRTUAL.contains(&name.as_str())
                            || !page.starts_with("field:")
                            || is_bound
                        {
                            continue;
                        }
                    }
                    if !VIRTUAL.contains(&name.as_str()) {
                        let reference = reference(&name);
                        self.bind_pill(
                            &mut bindings,
                            role,
                            &field,
                            reference,
                            datasource,
                            enabled,
                        )?;
                        continue;
                    }
                    if name == "Measure Names" {
                        let role = value_axis.filter(|_| role != "series").unwrap_or(role);
                        self.bind_measures(&mut bindings, role, &measures, datasource, enabled)?;
                    }
                }
            }
        }
        let is_text = self.shows_measures_as_text(attrs)?;
        if is_text {
            self.bind_measures(&mut bindings, "label", &measures, datasource, enabled)?;
        }
        let is_encoded = self.has_virtual_encoding(attrs, "Measure Names")?;
        if let Some(role) = value_axis.filter(|_| !is_encoded) {
            self.bind_measures(&mut bindings, role, &measures, datasource, enabled)?;
        }
        let is_bound = is_text || is_encoded || value_axis.is_some();
        let is_lost = !lists_every_measure
            && measures.is_empty()
            && Self::shows_measure_values(attrs)?
            && !bindings
                .roles
                .iter()
                .any(|(_, reference)| reference.starts_with("measure:"));
        if is_lost || (lists_every_measure && (measures.is_empty() || !is_bound)) {
            bindings.unavailable.get_or_insert(LISTED_MEASURES);
        }
        Ok(bindings)
    }

    fn share_totals(&self, attrs: &Py, filters: &[usize]) -> Result<Vec<(String, String)>> {
        for index in filters {
            let filter = &self.request.filters[*index];
            let is_chosen = ["operator", "manual_reason"]
                .iter()
                .any(|key| filter.attrs.attr(key).truthy());
            if !matches!(filter.top_n, TopN::Absent) || (is_chosen && is_aggregate_filter(filter)?)
            {
                return Ok(Vec::new());
            }
        }
        let Py::List(totals) = attrs.attr("panes").attr("totals") else {
            return Ok(Vec::new());
        };
        totals
            .iter()
            .map(|total| {
                Ok((
                    total.attr("pill").or(&EMPTY).text()?,
                    total.attr("measure").or(&EMPTY).text()?,
                ))
            })
            .collect()
    }

    fn blend_reason(
        &self,
        attrs: &Py,
        filters: &[usize],
        datasource: Option<&str>,
    ) -> Result<Option<&'static str>> {
        if !matches!(attrs.attr("blended_sources"), Py::List(_)) {
            return Ok(None);
        }
        match attrs.attr("blend_unavailable") {
            Py::Str(code) if code == "dimension" => return Ok(Some(BLENDED_DIMENSION)),
            Py::Str(code) if code == "link" => return Ok(Some(BLENDED_LINK)),
            Py::Str(code) if code == "unlinked" => return Ok(Some(BLENDED_UNLINKED)),
            Py::Str(_) => return Ok(Some(BLENDED_MEASURE)),
            _ => {}
        }
        let blended = as_list(attrs.attr("blended_sources"))?;
        for index in filters {
            let filter = &self.request.filters[*index];
            let is_top_n = !matches!(filter.top_n, TopN::Absent);
            let is_applied = is_top_n
                || filter.attrs.attr("operator").truthy()
                || filter.attrs.attr("relative_date").is_map();
            if !is_applied || VIRTUAL.contains(&logical(&filter.name).as_str()) {
                continue;
            }
            let foreign = text::qualified_full(strip(&filter.name))
                .map(|found| found.source)
                .filter(|source| Some(source.as_str()) != datasource && source != "Parameters");
            let is_aggregate = is_aggregate_filter(filter)?;
            let is_exact = match foreign {
                Some(source) => blended.contains(&source) && !is_aggregate && !is_top_n,
                None => blended.is_empty() || !is_aggregate,
            };
            if !is_exact {
                return Ok(Some(BLENDED_FILTER));
            }
        }
        Ok(None)
    }

    fn lists_every_measure(&self, attrs: &Py, filters: &[usize]) -> Result<bool> {
        let is_chosen = |index: &usize| {
            let filter = &self.request.filters[*index];
            logical(&filter.name) == "Measure Names"
                && ["operator", "manual_reason"]
                    .iter()
                    .any(|key| filter.attrs.attr(key).truthy())
        };
        Ok(matches!(attrs.attr("measure_values"), Py::List(_)) && !filters.iter().any(is_chosen))
    }

    fn placed_pills(&self, attrs: &Py, filters: &[usize]) -> Result<HashSet<String>> {
        let mut pills = Vec::new();
        for key in ["rows", "columns", "unread_pills"] {
            pills.extend(as_list(attrs.attr(key))?);
        }
        if let Py::Map(pairs) = attrs.attr("encodings") {
            for (_, fields) in pairs {
                pills.extend(as_list(fields)?);
            }
        }
        if let Py::List(sorts) = attrs.attr("sorts") {
            for sort in sorts {
                pills.push(sort.attr("using").or(&EMPTY).text()?);
            }
        }
        pills.extend(
            filters
                .iter()
                .map(|index| self.request.filters[*index].name.clone()),
        );
        Ok(pills.iter().map(|pill| instance(pill).to_owned()).collect())
    }

    fn listed_measures(
        &self,
        attrs: &Py,
        filters: &[usize],
        datasource: Option<&str>,
    ) -> Result<Vec<(String, String)>> {
        let placed = self.placed_pills(attrs, filters)?;
        let fields = datasource.and_then(|name| self.lookups.fields(name));
        let mut measures: Vec<(String, Vec<String>)> = Vec::new();
        for pill in as_list(attrs.attr("measure_values"))? {
            let name = lookup_field(fields, &logical(&pill));
            let reference = self.neutral_ref(&name, datasource);
            let is_measure = reference.starts_with("measure:");
            let shown = self.pill(&pill, &reference, false);
            let is_known = is_measure
                || matches!(shown, Pill::Aggregated(_))
                    && fields.is_some_and(|fields| fields.values().any(|known| *known == name));
            let is_listed = match shown {
                Pill::Rows => attrs.attr("disaggregated").truthy(),
                Pill::Own => is_measure || text::pill_prefixes(&pill) == ["usr"],
                Pill::Aggregated(_) if !is_measure => !placed.contains(instance(&pill)),
                _ => true,
            };
            if !is_listed {
                continue;
            }
            let is_local = text::qualified_full(&pill)
                .is_none_or(|found| Some(found.source.as_str()) == datasource);
            if !is_known || !is_local {
                return Ok(Vec::new());
            }
            self.spend(measures.len() + 1)?;
            match measures.iter_mut().find(|(known, _)| *known == reference) {
                Some((_, pills)) => pills.push(pill),
                None => measures.push((reference, vec![pill])),
            }
        }
        let mut listed = Vec::new();
        for (reference, mut pills) in measures {
            if pills.len() > 1 {
                let has_free = pills.iter().any(|pill| !placed.contains(instance(pill)));
                pills.retain(|pill| {
                    if has_free {
                        !placed.contains(instance(pill))
                    } else {
                        matches!(self.pill(pill, &reference, false), Pill::Own)
                    }
                });
                if pills.is_empty() || (!has_free && pills.len() > 1) {
                    return Ok(Vec::new());
                }
            }
            listed.extend(pills.into_iter().map(|pill| (pill, reference.clone())));
        }
        Ok(listed)
    }

    fn bind_measures(
        &self,
        bindings: &mut Bindings,
        role: &str,
        measures: &[(String, String)],
        datasource: Option<&str>,
        forecast: bool,
    ) -> Result<()> {
        for (pill, reference) in measures {
            self.spend(bindings.roles.len() + 1)?;
            self.bind_pill(
                bindings,
                role,
                pill,
                reference.clone(),
                datasource,
                forecast,
            )?;
            if let Some((_, alias)) = bindings.pills.last() {
                let alias = alias.clone();
                bindings.listed.push(alias);
            }
        }
        Ok(())
    }

    fn formula(&self, metric: &str) -> Option<String> {
        self.request
            .calculations
            .iter()
            .find(|calculation| {
                let name = logical(&calculation.name);
                metric == name
                    || metric
                        .strip_suffix(name.as_str())
                        .is_some_and(|owner| owner.ends_with('.'))
            })
            .and_then(|calculation| calculation.attrs.attr("formula").text().ok())
    }

    fn pill(&self, pill: &str, reference: &str, forecast: bool) -> Pill {
        let prefixes = text::pill_prefixes(pill);
        let prefix = match prefixes.as_slice() {
            [] => return Pill::Own,
            [_, inner, ..] if pill_operation(inner).is_some() => {
                if !forecast {
                    return Pill::Refused(PILL_TABLE_CALCULATION);
                }
                inner.as_str()
            }
            [prefix, ..] => prefix.as_str(),
        };
        if is_statistic(prefix) {
            return Pill::Refused(PILL_AGGREGATION);
        }
        if reference.starts_with("field:") && DATE_LEVELS.contains(&prefix) {
            return Pill::Refused(PILL_DATE_LEVEL);
        }
        let operation = pill_operation(prefix);
        let Some(metric) = reference.strip_prefix("measure:") else {
            return match operation {
                Some(operation) if reference.starts_with("field:") => Pill::Aggregated(operation),
                _ => Pill::Own,
            };
        };
        let default = self.request.metrics.get(metric).map_or("", String::as_str);
        let is_counted = matches!(operation, Some("count" | "count_distinct"));
        if default == "lod" && prefix != "usr" {
            return if is_counted {
                Pill::Refused(PILL_AGGREGATION)
            } else {
                Pill::Fixed
            };
        }
        let Some(operation) = operation else {
            return match prefix {
                "usr" => Pill::Own,
                "none" => Pill::Rows,
                "attr" if self.is_constant_measure(reference) => Pill::Aggregated("min"),
                _ => Pill::Refused(PILL_AGGREGATION),
            };
        };
        match default {
            "" | "include" | "blend" if operation == "sum" => Pill::Own,
            "" | "blend" => Pill::Refused(PILL_AGGREGATION),
            _ if default == operation && operation != "avg" && !is_counted => Pill::Own,
            _ => Pill::Aggregated(operation),
        }
    }

    fn has_plain_rows(&self, metric: &str, datasource: Option<&str>) -> bool {
        datasource.is_some_and(|datasource| {
            self.source_field(datasource, metric).is_some()
                && !self
                    .request
                    .metrics
                    .contains_key(&format!("{datasource}.{metric}"))
        }) && self.formula(metric).is_none()
    }

    fn bind_pill(
        &self,
        bindings: &mut Bindings,
        role: &str,
        pill: &str,
        mut reference: String,
        datasource: Option<&str>,
        forecast: bool,
    ) -> Result<()> {
        let total = bindings
            .totals
            .iter()
            .find(|(known, _)| known == pill)
            .map(|(_, measure)| self.neutral_ref(measure, datasource))
            .filter(|measure| measure.starts_with("measure:"));
        if let Some(total) = total {
            return bindings.bind(role, pill, total, None, forecast);
        }
        let mut aggregation = None;
        let metric = reference.strip_prefix("measure:").unwrap_or("").to_owned();
        match self.pill(pill, &reference, forecast) {
            Pill::Own => {}
            Pill::Aggregated(operation) => aggregation = Some(operation),
            Pill::Fixed => bindings.fixed.push(metric),
            Pill::Rows if !bindings.has_every_row && self.has_plain_rows(&metric, datasource) => {
                reference = format!("field:{metric}");
            }
            Pill::Rows => {
                bindings.unavailable.get_or_insert(PILL_ROWS);
            }
            Pill::Refused(reason) => {
                bindings.unavailable.get_or_insert(reason);
            }
        }
        bindings.bind(role, pill, reference, aggregation, forecast)
    }

    fn unavailable(&self, bindings: &Bindings, query: Option<&Query>) -> Option<&'static str> {
        if bindings.unavailable.is_some() {
            return bindings.unavailable;
        }
        let is_shown_twice = bindings.projections.iter().any(|(reference, (name, _))| {
            reference.strip_prefix("field:").is_some_and(|alias| {
                self.request.metrics.contains_key(name)
                    && bindings
                        .projections
                        .contains_key(&format!("measure:{alias}"))
            })
        });
        if is_shown_twice {
            return Some(PILL_ROWS);
        }
        let is_unread = |name: &String| {
            !self.request.metrics.contains_key(name)
                && self.request.calculations.iter().any(|calculation| {
                    matches!(calculation.unsupported, Some(Some(_)))
                        && logical(&calculation.name) == *name
                })
        };
        if bindings
            .projections
            .iter()
            .any(|(reference, (name, _))| reference.starts_with("field:") && is_unread(name))
        {
            return Some(UNREAD_CALCULATION);
        }
        let query = query?;
        let fields = self.lookups.fields(&query.datasource);
        let is_finer = |metric: &String| {
            let Some((kind, keys)) = self
                .formula(metric)
                .and_then(|formula| text::lod_keys(&formula))
            else {
                return true;
            };
            kind != "exclude"
                && keys.iter().any(|key| {
                    let key = lookup_field(fields, key);
                    !query
                        .group_by
                        .iter()
                        .any(|group| group["kind"] == "field_ref" && group["name"] == key.as_str())
                })
        };
        bindings.fixed.iter().any(is_finer).then_some(PILL_LOD)
    }

    fn is_constant_measure(&self, reference: &str) -> bool {
        let Some(name) = reference.strip_prefix("measure:") else {
            return false;
        };
        self.request
            .calculations
            .iter()
            .filter(|calculation| logical(&calculation.name) == name)
            .filter_map(|calculation| calculation.attrs.attr("formula").text().ok())
            .any(|formula| {
                let formula = strip(&formula);
                let body = formula
                    .strip_suffix(')')
                    .and_then(|body| body.split_once('('))
                    .filter(|(function, _)| {
                        ["avg", "min", "max", "sum", "attr"]
                            .contains(&lower(strip(function)).as_str())
                    })
                    .map_or(formula, |(_, body)| body);
                strip(body).parse::<f64>().is_ok()
            })
    }

    fn draw_as_bar(&self, attrs: &Py, mark: &str, bindings: &mut Bindings) -> Result<bool> {
        let joins_measures = match attrs.attr("encodings") {
            Py::Map(pairs) => pairs.iter().any(|(channel, fields)| {
                channel
                    .text()
                    .is_ok_and(|channel| lower(&channel) == "path")
                    && as_list(fields).is_ok_and(|fields| {
                        fields.iter().any(|field| logical(field) == "Measure Names")
                    })
            }),
            _ => false,
        };
        if lower(mark) != "line" || !joins_measures {
            return Ok(false);
        }
        let mut axis = None;
        for (key, role) in [("columns", "x_axis"), ("rows", "y_axis")] {
            if as_list(attrs.attr(key))?.iter().any(|field| {
                matches!(
                    logical(field).as_str(),
                    "Multiple Values" | "Measure Values"
                )
            }) {
                axis = Some(role);
            }
        }
        let is_series = |role: &str| role_family(role) == "series";
        let (constant, drawn): (Vec<_>, Vec<_>) = bindings
            .roles
            .iter()
            .filter(|(role, reference)| is_series(role) && reference.starts_with("measure:"))
            .map(|(_, reference)| reference.clone())
            .partition(|reference| self.is_constant_measure(reference));
        let (Some(axis), [drawn]) = (axis, drawn.as_slice()) else {
            return Ok(false);
        };
        if constant.is_empty() {
            return Ok(false);
        }
        bindings
            .roles
            .retain(|(role, reference)| !is_series(role) && !constant.contains(reference));
        add_role(&mut bindings.roles, axis, drawn.clone());
        Ok(true)
    }

    fn default_sort(&self, attrs: &Py, roles: &Roles, query: &Query) -> Vec<(Value, String)> {
        let direction = |name: &str| {
            let Py::List(sorts) = attrs.attr("sorts") else {
                return None;
            };
            let fields = self.lookups.fields(&query.datasource);
            sorts.iter().find_map(|sort| {
                let column = sort.attr("column").text().ok()?;
                let direction = lower(strip(&sort.attr("direction").text().ok()?));
                (sort.attr("kind").text().ok()? == "alphabetic"
                    && matches!(direction.as_str(), "asc" | "desc")
                    && lookup_field(fields, &logical(&column)) == name)
                    .then_some(direction)
            })
        };
        query
            .group_by
            .iter()
            .filter_map(|dimension| {
                let name = match dimension["kind"].as_str()? {
                    "func" => dimension["children"][0]["name"].as_str()?,
                    _ => dimension["name"].as_str()?,
                };
                let reference = format!("field:{name}");
                roles
                    .iter()
                    .any(|(role, bound)| {
                        axis_role(role).is_some()
                            && (*bound == reference || bound.starts_with(&format!("{reference}__")))
                    })
                    .then(|| {
                        (
                            dimension.clone(),
                            direction(name).unwrap_or_else(|| "asc".to_owned()),
                        )
                    })
            })
            .collect()
    }

    fn worksheet_sort(&self, attrs: &Py, roles: &Roles, query: &Query) -> Vec<(Value, String)> {
        let Py::List(sorts) = attrs.attr("sorts") else {
            return Vec::new();
        };
        let axis = |dimension: &Value| {
            let reference = format!("field:{}", dimension["name"].as_str()?);
            roles
                .iter()
                .find_map(|(role, bound)| (*bound == reference).then(|| axis_role(role))?)
                .map(|(vertical, _)| vertical)
        };
        let mut keys: Vec<(usize, Value, String)> = Vec::new();
        for sort in sorts {
            if let Some(key) = self
                .measure_sort(sort, &axis, query)
                .or_else(|| self.manual_sort(sort, query))
                && keys.iter().all(|(index, _, _)| *index != key.0)
            {
                keys.push(key);
            }
        }
        let Some((first, _, _)) = keys.first() else {
            return Vec::new();
        };
        if query.group_by.len() == 1 {
            return keys
                .into_iter()
                .map(|(_, key, direction)| (key, direction))
                .collect();
        }
        let leading = axis(&query.group_by[*first]);
        let (mut ordered, rest): (Vec<_>, Vec<_>) = self
            .default_sort(attrs, roles, query)
            .into_iter()
            .partition(|(dimension, _)| axis(dimension) == leading);
        ordered.extend(rest);
        let hidden: Vec<_> = keys
            .iter()
            .filter(|(index, _, _)| axis(&query.group_by[*index]).is_none())
            .map(|(_, key, direction)| (key.clone(), direction.clone()))
            .collect();
        ordered
            .into_iter()
            .flat_map(|(dimension, direction)| {
                let key = keys
                    .iter()
                    .find(|(index, _, _)| query.group_by[*index] == dimension)
                    .map(|(_, key, direction)| (key.clone(), direction.clone()));
                key.into_iter().chain([(dimension, direction)])
            })
            .chain(hidden)
            .collect()
    }

    fn manual_sort(&self, sort: &Py, query: &Query) -> Option<(usize, Value, String)> {
        let direction = lower(strip(&sort.attr("direction").text().ok()?));
        let column = sort.attr("column").or(&EMPTY).text().ok()?;
        let column = strip(&column);
        let mut buckets = as_list(sort.attr("values")).ok()?;
        buckets.retain(|bucket| bucket != "%all%");
        let is_foreign = column
            .rsplit_once("].[")
            .is_some_and(|(source, _)| source.trim_matches(['[', ']']) != query.datasource);
        if !matches!(direction.as_str(), "asc" | "desc")
            || sort.attr("kind").text().ok()? != "manual"
            || column.is_empty()
            || buckets.is_empty()
            || is_foreign
        {
            return None;
        }
        let name = lookup_field(self.lookups.fields(&query.datasource), &logical(column));
        let index = query
            .group_by
            .iter()
            .position(|dimension| dimension["name"] == name)?;
        let dimension = &query.group_by[index];
        if dimension["kind"] != "field_ref" {
            return None;
        }
        let literal = |value: Value| {
            let mut found = expression("literal", "", "");
            found["value"] = value;
            found
        };
        let mut rank = literal(json!(["integer", buckets.len().to_string()]));
        for (place, bucket) in buckets.iter().enumerate().rev() {
            let mut test = expression("binary", "", "");
            test["op"] = json!("eq");
            test["children"] = json!([dimension, literal(listed_value(bucket)?)]);
            let mut choice = expression("conditional", "", "");
            choice["children"] =
                json!([test, literal(json!(["integer", place.to_string()])), rank]);
            rank = choice;
        }
        let mut key = expression("agg", "min", "");
        key["children"] = json!([rank]);
        Some((index, key, direction))
    }

    fn measure_sort(
        &self,
        sort: &Py,
        axis: &impl Fn(&Value) -> Option<bool>,
        query: &Query,
    ) -> Option<(usize, Value, String)> {
        let direction = lower(strip(&sort.attr("direction").text().ok()?));
        if !matches!(direction.as_str(), "asc" | "desc") {
            return None;
        }
        let kind = sort.attr("kind").text().ok()?;
        if !matches!(kind.as_str(), "shelf" | "computed" | "sort") {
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
        let index = if column.is_empty() {
            (query.group_by.len() == 1).then_some(0)?
        } else {
            let name = resolve(column);
            query
                .group_by
                .iter()
                .position(|dimension| dimension["name"] == name)?
        };
        let dimension = &query.group_by[index];
        if dimension["kind"] != "field_ref" {
            return None;
        }
        let pill = using.rsplit("].[").next()?.trim_matches(['[', ']']);
        text::bare_field(pill)?;
        let prefix = lower(pill.split_once(':')?.0);
        let aggregate = match prefix.as_str() {
            "cnt" | "count" => "count",
            "cntd" | "ctd" => "count_distinct",
            "sum" | "avg" | "min" | "max" | "usr" => prefix.as_str(),
            _ => return None,
        };
        let outside: Vec<Value> = query
            .group_by
            .iter()
            .filter(|other| {
                *other != dimension && (kind == "computed" || axis(other) != axis(dimension))
            })
            .cloned()
            .collect();
        let field = resolve(using);
        let plain_total = || {
            let is_known =
                fields.is_some_and(|fields| fields.values().any(|known| *known == field));
            if !outside.is_empty()
                || aggregate == "usr"
                || !is_known
                || self.formula(&field).is_some()
            {
                return None;
            }
            let mut total = expression("agg", aggregate, "");
            total["children"] = json!([expression("field_ref", &field, "")]);
            Some((index, total, direction.clone()))
        };
        let Some(name) = self.resolve_measure(&field, Some(&query.datasource)) else {
            return plain_total();
        };
        let metric = self.request.metrics.get(&name)?;
        let measure = expression("measure_ref", &name, "");
        if metric == "lod" || metric == "include" {
            return Some((index, measure, direction));
        }
        if aggregate != "usr" && metric != aggregate {
            return plain_total();
        }
        let key = if outside.is_empty() {
            measure
        } else if metric == "blend" {
            return None;
        } else {
            let mut total = expression("lod", "exclude", "");
            total["children"] = std::iter::once(measure).chain(outside).collect();
            total
        };
        Some((index, key, direction))
    }

    fn visual_query(
        &self,
        attrs: &Py,
        bindings: &Bindings,
        filters: &[usize],
        forecast: Option<&Py>,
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
        let own_fields = self.lookups.fields(&datasource);
        let blended = as_list(attrs.attr("blended_sources"))?;
        for index in filters {
            let filter = &self.request.filters[*index];
            self.spend(1)?;
            let name = logical(&filter.name);
            let entity = text::qualified_full(strip(&filter.name))
                .map(|found| found.source)
                .filter(|source| *source != datasource && blended.contains(source));
            let fields = match &entity {
                Some(source) => self.lookups.fields(source),
                None => own_fields,
            };
            let context = lower(&filter.attrs.attr("context").or(&EMPTY).text()?) == "true";
            let mut apply = |mut predicate: Predicate| {
                predicate.target["entity"] = json!(entity.as_deref().unwrap_or(""));
                predicate.context = context;
                predicates.push(predicate);
            };
            let field = || {
                fields
                    .and_then(|lookup| lookup.get(&name))
                    .unwrap_or(&name)
                    .clone()
            };
            if let Some((low, end)) = self.relative_bounds(&filter.attrs)? {
                for (operator, bound) in [("gte", low), ("lt", end)] {
                    apply(Predicate::field(
                        operator,
                        &field(),
                        vec![json!(["string", bound])],
                    ));
                }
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
            if is_aggregate_filter(filter)? {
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
            apply(Predicate::field(
                &operator,
                &field(),
                values.iter().map(Py::encode).collect(),
            ));
        }
        let mut query = Query {
            datasource,
            select,
            filters: predicates,
            group_by,
            sort_by,
            limit,
            aggregate_filters: Vec::new(),
        };
        if query.sort_by.is_empty() {
            query.sort_by = self.worksheet_sort(attrs, roles, &query);
        }
        if query.sort_by.is_empty() {
            query.sort_by = self.default_sort(attrs, roles, &query);
        }
        let is_forecast = forecast.is_some_and(|attrs| attrs.attr("enabled").truthy());
        for index in filters {
            let filter = &self.request.filters[*index];
            if !is_forecast
                && is_aggregate_filter(filter)?
                && self.keeps_the_view_detail(attrs, &query)?
                && let Some(predicates) = self.aggregate_predicates(filter, &query)?
            {
                query.filters.extend(predicates);
                query.aggregate_filters.push(*index);
            }
        }
        Ok(Some(query))
    }

    fn aggregate_predicates(
        &self,
        filter: &SourceFilter,
        query: &Query,
    ) -> Result<Option<Vec<Predicate>>> {
        let Some(target) = self.aggregate_target(&filter.name, &query.datasource) else {
            return Ok(None);
        };
        let Py::List(values) = filter.attrs.attr("values") else {
            return Ok(None);
        };
        let values: Vec<Value> = values.iter().map(Py::encode).collect();
        if values
            .iter()
            .any(|value| value[0] != "integer" && value[0] != "decimal")
        {
            return Ok(None);
        }
        let operator = filter.attrs.attr("operator").or(&EMPTY).text()?;
        let bounds: Vec<&str> = match (operator.as_str(), values.len()) {
            ("is_not_null", 0) => Vec::new(),
            ("gte", 1) => vec!["gte"],
            ("lte", 1) => vec!["lte"],
            ("between", 2) => vec!["gte", "lte"],
            _ => return Ok(None),
        };
        let predicate = |op: &str, values: Vec<Value>| Predicate {
            op: op.to_owned(),
            target: target.clone(),
            values,
            context: false,
        };
        Ok(Some(
            std::iter::once(predicate("is_not_null", Vec::new()))
                .chain(
                    bounds
                        .into_iter()
                        .zip(values)
                        .map(|(op, value)| predicate(op, vec![value])),
                )
                .collect(),
        ))
    }

    fn aggregate_target(&self, pill: &str, datasource: &str) -> Option<Value> {
        let clean = pill.rsplit("].[").next()?.trim_matches(['[', ']']);
        if let Some((source, _)) = pill.rsplit_once("].[")
            && source.trim_matches(['[', ']']) != datasource
        {
            return None;
        }
        let prefix = lower(clean.split_once(':')?.0);
        let function = match prefix.as_str() {
            "cnt" | "count" => "count",
            "cntd" | "ctd" => "count_distinct",
            "sum" | "avg" | "min" | "max" | "usr" => prefix.as_str(),
            _ => return None,
        };
        let raw = logical(clean);
        let fields = self.lookups.fields(datasource)?;
        let name = fields.get(&raw)?;
        if self.needs_the_whole_view(name, datasource, &mut HashSet::new()) {
            return None;
        }
        let metric = self
            .resolve_measure(name, Some(datasource))
            .filter(|metric| {
                self.request.entities.get(metric).map(String::as_str)
                    == Some(datasource.trim_matches(['[', ']']))
            });
        if let Some(metric) = metric
            && (function == "usr" || self.request.metrics[&metric] == function)
        {
            return Some(expression("measure_ref", &metric, ""));
        }
        let is_calculated = self
            .request
            .calculations
            .iter()
            .any(|calculation| logical(&calculation.name) == *name);
        if function == "usr" || is_calculated {
            return None;
        }
        let mut target = expression("agg", function, "");
        target["children"] = json!([expression("field_ref", name, "")]);
        Some(target)
    }

    fn needs_the_whole_view(
        &self,
        name: &str,
        datasource: &str,
        seen: &mut HashSet<String>,
    ) -> bool {
        let name = name
            .strip_prefix(datasource)
            .and_then(|name| name.strip_prefix('.'))
            .unwrap_or(name);
        if !seen.insert(name.to_owned()) {
            return false;
        }
        let is_plain_metric = self
            .resolve_measure(name, Some(datasource))
            .is_none_or(|metric| {
                matches!(
                    self.request.metrics[&metric].as_str(),
                    "" | "sum" | "avg" | "min" | "max" | "count" | "count_distinct"
                )
            });
        !is_plain_metric
            || self
                .request
                .calculations
                .iter()
                .filter(|calculation| logical(&calculation.name) == name)
                .any(|calculation| {
                    let Ok(formula) = calculation.attrs.attr("formula").or(&EMPTY).text() else {
                        return true;
                    };
                    matches!(calculation.unsupported, Some(Some(_)))
                        || formula.contains('{')
                        || text::called_functions(&formula).iter().any(|function| {
                            WHOLE_VIEW_FUNCTIONS.contains(&function.as_str())
                                || WHOLE_VIEW_PREFIXES
                                    .iter()
                                    .any(|prefix| function.starts_with(prefix))
                        })
                        || text::bracketed(&formula).iter().any(|field| {
                            let field = lookup_field(self.lookups.fields(datasource), field);
                            self.needs_the_whole_view(&field, datasource, seen)
                        })
                })
    }

    fn keeps_the_view_detail(&self, attrs: &Py, query: &Query) -> Result<bool> {
        let datasource = query.datasource.as_str();
        let datasources = as_list(attrs.attr("datasources"))?;
        if attrs.attr("mixed_detail").truthy()
            || query.limit.is_some()
            || datasources
                .iter()
                .any(|name| name != "Parameters" && name != datasource)
        {
            return Ok(false);
        }
        let mut pills = as_list(attrs.attr("unread_pills"))?;
        for (key, _) in BINDING_SOURCES {
            pills.extend(as_list(attrs.attr(key))?);
        }
        if let Py::Map(pairs) = attrs.attr("encodings") {
            for (_, fields) in pairs {
                pills.extend(as_list(fields)?);
            }
        }
        let fields = self.lookups.fields(datasource);
        let groups: HashSet<&str> = query
            .group_by
            .iter()
            .filter_map(|group| match group["kind"].as_str()? {
                "func" => group["children"][0]["name"].as_str(),
                _ => group["name"].as_str(),
            })
            .collect();
        for pill in pills {
            let raw = logical(&pill);
            if VIRTUAL.contains(&raw.as_str()) {
                continue;
            }
            let clean = pill.rsplit("].[").next().unwrap_or(&pill);
            let prefix = clean
                .trim_matches(['[', ']'])
                .split_once(':')
                .map(|(prefix, _)| lower(prefix));
            let name = lookup_field(fields, &raw);
            let reference = self.neutral_ref(&name, Some(datasource));
            let is_kept = match prefix.as_deref() {
                Some("none" | "yr") => {
                    reference.starts_with("field:") && groups.contains(name.as_str())
                }
                Some("sum" | "avg" | "min" | "max" | "usr") => reference.starts_with("measure:"),
                Some("cnt" | "count" | "cntd" | "ctd") => {
                    text::bare_field(clean.trim_matches(['[', ']'])).is_some()
                }
                _ => false,
            };
            if !is_kept {
                return Ok(false);
            }
        }
        let is_plain = |expression: &Value| {
            expression["name"].as_str().is_some_and(|name| {
                !self.needs_the_whole_view(name, datasource, &mut HashSet::new())
            })
        };
        Ok(query
            .select
            .iter()
            .map(|item| &item["expression"])
            .filter(|expression| expression["kind"] != "parameter_ref")
            .chain(
                query
                    .filters
                    .iter()
                    .filter(|predicate| !predicate.is_aggregate())
                    .map(|predicate| &predicate.target),
            )
            .all(is_plain)
            && query.sort_by.iter().all(|(key, _)| {
                (query.group_by.contains(key) && !query.group_by.contains(&key["children"][0]))
                    || query.select.iter().any(|item| {
                        item["expression"] == *key
                            && item["aggregation"].is_null()
                            && key["kind"] == "measure_ref"
                    })
            }))
    }

    fn is_undated(&self, roles: &Roles, datasource: Option<&str>) -> bool {
        roles
            .iter()
            .find_map(|(_, reference)| reference.strip_prefix("field:"))
            .zip(datasource)
            .and_then(|(name, datasource)| self.source_field(datasource, name))
            .is_some_and(|field| {
                Self::has_datatype(field, &["boolean", "integer", "real", "string"])
            })
    }

    fn forecast(
        &self,
        node: Option<&Py>,
        datasource: Option<&str>,
        roles: &mut Roles,
    ) -> Result<Option<Value>> {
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
        if self.is_undated(roles, datasource) {
            return Ok(None);
        }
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
        for (role, reference) in FORECAST_COLUMNS {
            set_role(roles, role, reference);
        }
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

    fn geometry(attrs: &Py, page: Option<(f64, f64)>) -> Result<Geometry> {
        let mut x = Self::coordinate(attrs, "x", None)?;
        let mut y = Self::coordinate(attrs, "y", None)?;
        let mut width = Self::coordinate(attrs, "w", Some("width"))?;
        let mut height = Self::coordinate(attrs, "h", Some("height"))?;
        if let Some((page_width, page_height)) = page {
            x = x * page_width / 100000.0;
            width = width * page_width / 100000.0;
            y = y * page_height / 100000.0;
            height = height * page_height / 100000.0;
        }
        let zero = Py::Int("0".to_owned());
        let Some(Int::Small(z)) = py::int(attrs.attr_or("z_order", &zero).or(&zero))? else {
            return Err("z_order conversion".into());
        };
        let mut hidden = false;
        for key in ["hidden", "hidden-by-user"] {
            hidden |= attrs.attr(key).text()?.eq_ignore_ascii_case("true");
        }
        let geometry = Geometry {
            x,
            y,
            width,
            height,
            z: i64::try_from(z)?,
            floating: attrs.attr("floating").truthy(),
            hidden,
            full: true,
        };
        geometry.presentation()?;
        Ok(geometry)
    }

    fn normalized_layout(&self, dashboard: &Dashboard) -> Result<Option<(f64, f64)>> {
        let side = |key: &str, fallback: f64| -> Result<f64> {
            let value = Self::coordinate(dashboard.attrs.attr_or("size", &EMPTY_MAP), key, None)?;
            Ok(if value > 0.0 {
                value.clamp(240.0, 20_000.0)
            } else {
                fallback
            })
        };
        for zone in &dashboard.zones {
            let values = [
                Self::coordinate(&zone.attrs, "x", None)?,
                Self::coordinate(&zone.attrs, "y", None)?,
                Self::coordinate(&zone.attrs, "w", Some("width"))?,
                Self::coordinate(&zone.attrs, "h", Some("height"))?,
            ];
            if values.iter().map(|value| value.abs()).fold(0.0, f64::max) > 5000.0 {
                return Ok(Some((
                    side("width", DEFAULT_PAGE.0)?,
                    side("height", DEFAULT_PAGE.1)?,
                )));
            }
        }
        Ok(None)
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
        let mut bindings = Vec::new();
        for (index, (role, reference)) in visual.roles.iter().enumerate() {
            self.spend(1)?;
            if visual.forecast.is_some()
                && FORECAST_COLUMNS.contains(&(role.as_str(), reference.as_str()))
            {
                continue;
            }
            let Some(field_role) = presented_role(&visual.kind, role_family(role)) else {
                continue;
            };
            let field = reference
                .split_once(':')
                .map_or(reference.as_str(), |(_, name)| name);
            let (field, operation) = projections
                .get(reference)
                .map_or((field, None), |(name, op)| (name.as_str(), *op));
            let display = self.lookups.shown_name(datasource, reference, field);
            bindings.push(json!({
                "binding_id": format!("{}::{}_{}", visual.name, role, index),
                "field_name": field,
                "aggregation": operation,
                "role": field_role,
                "display_name": display,
            }));
        }
        let mut presentation = json!({
            "visual_id": visual.name,
            "intent": intent(&visual.kind),
            "title": visual.title,
            "geometry": visual.geometry.presentation()?,
            "bindings": bindings,
        });
        if let Some(reason) = visual.unavailable {
            presentation["query_unavailable_reason"] = json!(reason);
        }
        Ok(presentation)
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

    fn selected_values(&self, dashboard: &Dashboard, field: &str) -> Result<Vec<Value>> {
        let field = logical(field);
        let mut selected: Option<Vec<Value>> = None;
        for zone in &dashboard.zones {
            let name = zone.attrs.attr("name").or(&zone.name).or(&EMPTY).text()?;
            let Some(index) = self.by_name.get(name.as_str()) else {
                continue;
            };
            for index in &self.request.worksheets[*index].filters {
                self.spend(1)?;
                let filter = &self.request.filters[*index];
                let operator = filter.attrs.attr("operator").or(&EMPTY).text()?;
                let Py::List(values) = filter.attrs.attr("values") else {
                    continue;
                };
                if logical(&filter.name) != field
                    || !["eq", "in"].contains(&operator.as_str())
                    || is_aggregate_filter(filter)?
                {
                    continue;
                }
                let values: Vec<Value> = values.iter().map(Py::encode).collect();
                if selected.as_ref().is_some_and(|known| *known != values) {
                    return Ok(Vec::new());
                }
                selected = Some(values);
            }
        }
        Ok(selected.unwrap_or_default())
    }

    fn controls(
        &self,
        dashboard: &Dashboard,
        sheets: &[String],
        normalized: Option<(f64, f64)>,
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
                |source, name| self.lookups.caption(source, name),
            );
            let authored = strip(&raw.attr("title").or(&EMPTY).text()?).to_owned();
            let clean = logical(&field_name);
            let caption = if raw.attr("field").truthy() {
                self.lookups.caption(&control_datasource, &clean)
            } else {
                self.lookups.caption("Parameters", &clean)
            };
            if let Some(caption) = caption
                && (authored.is_empty()
                    || logical(&authored).replace("]]", "]") == clean.replace("]]", "]"))
            {
                title = caption;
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
            let control_source =
                (!control_datasource.is_empty()).then_some(control_datasource.as_str());
            let role_labels = self.role_labels(&roles, &HashMap::new(), control_source);
            let role_formats = self.code_formats(&roles, &HashMap::new(), control_source);
            let mut visual = Visual {
                image: None,
                name: control_id.clone(),
                sheet: String::new(),
                kind: "slicer".to_owned(),
                page: dashboard.name.clone(),
                title: title.clone(),
                roles,
                geometry,
                query: None,
                map_style: None,
                connect_by: None,
                is_horizontal: false,
                has_second_axis: false,
                custom_spec: None,
                forecast: None,
                liveness: self.control_liveness(&reference),
                format: None,
                role_formats,
                role_labels,
                unavailable: None,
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
                _ if raw.attr("field").truthy() => self.selected_values(dashboard, &field_name)?,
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
            if condition_values.is_empty() || field_name.starts_with("none:") {
                field_name = logical(&field_name);
            }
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

    fn page_actions(&self, page: &Dashboard, visuals: &[Visual]) -> Result<PageActions> {
        let mut result = PageActions::default();
        let sheets: Vec<&Visual> = visuals
            .iter()
            .filter(|visual| visual.page == page.name && !visual.sheet.is_empty())
            .collect();
        for (index, action) in self.request.actions.iter().enumerate() {
            let attrs = &action.attrs;
            let kind = action_kind(attrs)?;
            let source_page = attrs.attr("source_dashboard").or(&EMPTY).text()?;
            let source_sheet = attrs.attr("source_worksheet").or(&EMPTY).text()?;
            let is_own_page = if source_page.is_empty() {
                !source_sheet.is_empty()
                    && (page.is_sheet || matches!(kind, "filter" | "highlight"))
            } else {
                source_page == page.source
            };
            if !is_own_page {
                continue;
            }
            let excluded = as_list(attrs.attr("source_excluded"))?;
            let sources: Vec<&Visual> = sheets
                .iter()
                .copied()
                .filter(|visual| {
                    (source_sheet.is_empty() || visual.sheet == source_sheet)
                        && !excluded.contains(&visual.sheet)
                })
                .collect();
            if sources.is_empty() {
                continue;
            }
            self.spend(sheets.len() * sources.len())?;
            let id = format!("{}::action_{index}_{}", page.name, action.name);
            let is_hover = attrs.attr("activation").text()? == "on-hover";
            let hover = is_hover.then_some(CLICKED_ACTION);
            let outcome = match kind {
                "filter" => Self::filter_action(page, &id, action, &sources, &sheets, &mut result)?
                    .or(hover),
                "highlight" => self
                    .highlight_action(page, &id, action, &sources, &sheets, &mut result)?
                    .or(hover),
                "" => Some(UNKNOWN_ACTION),
                _ if is_hover => Some(HOVER_ACTION),
                _ => self.mark_action(page, index, kind, &sources, &mut result)?,
            };
            result.outcomes.push((index, outcome));
        }
        Ok(result)
    }

    fn action_targets<'v>(
        page: &Dashboard,
        attrs: &Py,
        sheets: &[&'v Visual],
    ) -> Result<Option<Vec<&'v Visual>>> {
        let target = attrs.attr("command_target").or(&EMPTY).text()?;
        let exclude = attrs.attr("command_exclude").or(&EMPTY).text()?;
        let excluded: Vec<&str> = exclude.split(',').map(strip).collect();
        let is_page = target.is_empty() || target == page.source;
        let targets: Vec<&Visual> = sheets
            .iter()
            .copied()
            .filter(|visual| {
                (is_page || visual.sheet == target) && !excluded.contains(&visual.sheet.as_str())
            })
            .collect();
        Ok((is_page || !targets.is_empty()).then_some(targets))
    }

    fn filter_action(
        page: &Dashboard,
        id: &str,
        action: &Action,
        sources: &[&Visual],
        sheets: &[&Visual],
        result: &mut PageActions,
    ) -> Result<Outcome> {
        let Some(targets) = Self::action_targets(page, &action.attrs, sheets)? else {
            return Ok(Some(FILTER_ACTION));
        };
        for (position, source) in sources.iter().enumerate() {
            result.rules.push(Rule {
                id: numbered(id, position),
                source: source.name.clone(),
                targets: targets
                    .iter()
                    .filter(|target| target.name != source.name)
                    .map(|target| target.name.clone())
                    .collect(),
                behavior: "filter",
                field: String::new(),
            });
        }
        Ok(None)
    }

    fn highlight_action(
        &self,
        page: &Dashboard,
        id: &str,
        action: &Action,
        sources: &[&Visual],
        sheets: &[&Visual],
        result: &mut PageActions,
    ) -> Result<Outcome> {
        let Some(targets) = Self::action_targets(page, &action.attrs, sheets)? else {
            return Ok(Some(HIGHLIGHT_ACTION));
        };
        let captions = action.attrs.attr("command_field_captions");
        let captions = captions.or(&EMPTY).text()?;
        let mut outcome = None;
        let mut position = 0;
        for source in sources {
            let detail = mark_detail(source);
            let fields = self.lookups.fields(datasource_of(source));
            let chosen: Vec<String> = captions
                .split(',')
                .map(strip)
                .filter(|caption| !caption.is_empty())
                .map(|caption| format!("field:{}", lookup_field(fields, caption)))
                .collect();
            if chosen.iter().any(|field| !detail.contains(field)) {
                outcome = Some(HIGHLIGHT_ACTION);
                continue;
            }
            let mut by_field: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for target in targets.iter().filter(|target| target.name != source.name) {
                let known = mark_detail(target);
                let shared: Vec<&String> = detail
                    .iter()
                    .filter(|field| {
                        known.contains(*field) && (chosen.is_empty() || chosen.contains(*field))
                    })
                    .collect();
                let can_highlight = shared.len() == 1
                    && shared[0].starts_with("field:")
                    && SELECTABLE_KINDS.contains(&source.kind.as_str())
                    && HIGHLIGHTED_KINDS.contains(&target.kind.as_str())
                    && datasource_of(source) == datasource_of(target);
                if can_highlight {
                    by_field
                        .entry(shared[0].clone())
                        .or_default()
                        .push(target.name.clone());
                } else if !shared.is_empty() {
                    outcome = Some(HIGHLIGHT_ACTION);
                }
            }
            for (field, targets) in by_field {
                result.rules.push(Rule {
                    id: numbered(id, position),
                    source: source.name.clone(),
                    targets,
                    behavior: "highlight",
                    field,
                });
                position += 1;
            }
        }
        Ok(outcome)
    }

    fn mark_action(
        &self,
        page: &Dashboard,
        index: usize,
        kind: &str,
        sources: &[&Visual],
        result: &mut PageActions,
    ) -> Result<Outcome> {
        let action = &self.request.actions[index];
        let attrs = &action.attrs;
        let reason = match kind {
            "url" => URL_ACTION,
            "parameter" => PARAMETER_ACTION,
            "set" => SET_ACTION,
            _ => NAVIGATION_ACTION,
        };
        let is_menu = attrs.attr("activation").text()? == "explicitly";
        let activation = if is_menu { "menu" } else { "select" };
        let label = action_label(action)?;
        let names_a_sheet = attrs.attr("source_worksheet").truthy();
        let mut outcome = None;
        let mut has_source = false;
        for source in sources {
            let detail = mark_detail(source);
            let bound = match kind {
                "url" => self.url_action(page, attrs, source, &detail)?,
                "parameter" => self.parameter_action(attrs, source, &detail)?,
                "set" => self.set_action(attrs, &detail)?,
                _ => self.navigation_action(attrs)?,
            };
            let Some(bound) = bound else {
                if names_a_sheet {
                    outcome = Some(reason);
                }
                continue;
            };
            if detail.is_empty() || !SELECTABLE_KINDS.contains(&source.kind.as_str()) {
                outcome = Some(reason);
                continue;
            }
            has_source = true;
            let mut values = vec![json!(["string", label]), json!(["string", activation])];
            values.extend(bound.values);
            result.interactions.push(json!({
                "name": format!("{}::action_{index}->{}", page.name, source.name),
                "source": source.name,
                "target": bound.target.as_ref().unwrap_or(&source.name),
                "kind": bound.kind,
                "data_role": bound.data_role,
                "values": values,
            }));
        }
        Ok(outcome.or((!has_source).then_some(reason)))
    }

    fn source_field(&self, datasource: &str, name: &str) -> Option<&Py> {
        self.request
            .datasources
            .iter()
            .filter(|item| item.name == datasource)
            .flat_map(|item| &item.fields)
            .find(|field| logical(&field.name) == name)
            .map(|field| &field.attrs)
    }

    fn has_datatype(attrs: &Py, datatypes: &[&str]) -> bool {
        attrs
            .attr("datatype")
            .text()
            .is_ok_and(|datatype| datatypes.contains(&datatype.as_str()))
    }

    fn url_action(
        &self,
        page: &Dashboard,
        attrs: &Py,
        source: &Visual,
        detail: &[String],
    ) -> Result<Option<BoundAction>> {
        for zone in &page.zones {
            if zone_kind(zone)? == "web" {
                return Ok(None);
            }
        }
        let raw = attrs.attr("target_url").or(&EMPTY).text()?;
        let Some(parts) = text::url_template(strip(&raw)) else {
            return Ok(None);
        };
        let datasource = datasource_of(source);
        let prefix = if attrs.attr("url_escape").truthy() {
            "encoded:"
        } else {
            ""
        };
        let mut values = Vec::with_capacity(parts.len());
        for (index, part) in parts.into_iter().enumerate() {
            if index % 2 == 0 {
                values.push(json!(["string", part]));
                continue;
            }
            let pill = match text::qualified_full(&part) {
                Some(found) if found.source != datasource => return Ok(None),
                Some(found) => found.field,
                None => part,
            };
            if pill.contains(':') && !pill.starts_with("none:") {
                return Ok(None);
            }
            let name = lookup_field(self.lookups.fields(datasource), &logical(&pill));
            let reference = format!("field:{name}");
            let is_plain = self.source_field(datasource, &name).is_some_and(|field| {
                Self::has_datatype(field, &["string"])
                    || (Self::has_datatype(field, &["integer"])
                        && !field.attr("default-format").truthy())
            });
            if !is_plain || !detail.contains(&reference) {
                return Ok(None);
            }
            values.push(json!(["string", format!("{prefix}{reference}")]));
        }
        Ok(Some(BoundAction {
            kind: "open_url",
            data_role: String::new(),
            target: None,
            values,
        }))
    }

    fn parameter_action(
        &self,
        attrs: &Py,
        source: &Visual,
        detail: &[String],
    ) -> Result<Option<BoundAction>> {
        let target = logical(&attrs.attr("param_target_parameter").or(&EMPTY).text()?);
        let parameter = self.request.parameters.iter().find(|parameter| {
            !parameter.secured
                && !parameter.attrs.attr("is_range").truthy()
                && logical(&parameter.name) == target
        });
        let (Some(parameter), Some(query)) = (parameter, &source.query) else {
            return Ok(None);
        };
        let aggregation = attrs.attr("aggregation").or(&EMPTY).text()?;
        if !["", "attr", "none", "sum", "avg", "min", "max"].contains(&aggregation.as_str()) {
            return Ok(None);
        }
        let raw = attrs.attr("param_source_field").or(&EMPTY).text()?;
        let pill = match text::qualified_full(&raw) {
            Some(found) if found.source != query.datasource => return Ok(None),
            Some(found) => found.field,
            None => raw.trim_matches(['[', ']']).to_owned(),
        };
        let prefix = pill.split_once(':').map_or("none", |(prefix, _)| prefix);
        let name = lookup_field(self.lookups.fields(&query.datasource), &logical(&pill));
        let reference = self.neutral_ref(&name, Some(&query.datasource));
        let is_shown = match reference.strip_prefix("measure:") {
            Some(metric) => {
                (prefix == "usr" || self.request.metrics[metric] == prefix)
                    && query.select.iter().any(|item| {
                        item["expression"]["kind"] == "measure_ref"
                            && item["expression"]["name"] == metric
                            && item["aggregation"].is_null()
                            && item["alias"] == metric
                    })
            }
            None => {
                prefix == "none"
                    && detail.contains(&reference)
                    && self
                        .source_field(&query.datasource, &name)
                        .is_some_and(|field| {
                            Self::has_datatype(field, &["boolean", "integer", "real", "string"])
                        })
            }
        };
        if !is_shown {
            return Ok(None);
        }
        let clear = match attrs.attr("clear_option").or(&EMPTY).text()?.as_str() {
            "" | "do-nothing" => json!(["null", null]),
            "set-value" => {
                let raw = attrs.attr("clear_value").or(&EMPTY).text()?;
                match raw.split_once(':') {
                    Some(("i", value)) if value.parse::<i64>().is_ok() => json!(["integer", value]),
                    Some(("s", value)) => json!(["string", value.trim_matches('"')]),
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
        let mut values = vec![json!(["string", reference]), clear];
        if let Py::List(allowed) = parameter.attrs.attr("allowed") {
            values.extend(allowed.iter().map(Py::encode));
        }
        Ok(Some(BoundAction {
            kind: "set_parameter",
            data_role: format!("parameter:{target}"),
            target: None,
            values,
        }))
    }

    fn set_action(&self, attrs: &Py, detail: &[String]) -> Result<Option<BoundAction>> {
        let target = logical(&attrs.attr("param_target_group").or(&EMPTY).text()?);
        let reference = format!("field:{}", attrs.attr("set_field").or(&EMPTY).text()?);
        let mode = attrs.attr("set_mode").or(&EMPTY).text()?;
        let clear = attrs.attr("param_selection_clear_set_option");
        let clear = clear.or(&EMPTY).text()?;
        let starts_empty = self.request.empty_set_parameters.contains(&target);
        let can_change =
            mode == "assign" || (starts_empty && ["add", "remove"].contains(&mode.as_str()));
        if !self.request.set_parameters.contains(&target)
            || !detail.contains(&reference)
            || !can_change
            || !["exclude-all", "do-nothing"].contains(&clear.as_str())
        {
            return Ok(None);
        }
        Ok(Some(BoundAction {
            kind: "set_members",
            data_role: format!("parameter:{target}"),
            target: None,
            values: [reference, mode, clear]
                .into_iter()
                .map(|value| json!(["string", value]))
                .collect(),
        }))
    }

    fn navigation_action(&self, attrs: &Py) -> Result<Option<BoundAction>> {
        let pages: HashSet<&String> = as_list(attrs.attr("navigation_targets"))?
            .iter()
            .filter_map(|name| self.page_ids.get(name))
            .collect();
        let mut pages = pages.into_iter();
        let (Some(page), None) = (pages.next(), pages.next()) else {
            return Ok(None);
        };
        Ok(Some(BoundAction {
            kind: "page_navigation",
            data_role: String::new(),
            target: Some(page.clone()),
            values: Vec::new(),
        }))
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

    fn button_page(&self, zone: &Zone, pages: &HashSet<String>) -> Result<Option<&String>> {
        let sheet = zone.attrs.attr("button").attr("sheet");
        Ok(self
            .page_ids
            .get(&sheet.or(&EMPTY).text()?)
            .filter(|page| pages.contains(*page)))
    }

    fn worksheet_zone(&self, zone: &Zone) -> Result<bool> {
        let kind = zone_kind(zone)?;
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
        let mut taken = HashSet::new();
        let mut page_datasources = HashSet::new();
        let mut aggregate_conditions = Vec::new();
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
            let id = zone.attrs.get("id").map(Py::text).transpose()?;
            let name = unique_name(&mut taken, base, id.as_deref());
            sheets.push(name.clone());
            let filters: &[usize] = worksheet.map_or(&[], |worksheet| &worksheet.filters);
            let ws_datasource = self.worksheet_datasource(attrs)?;
            let Sheet {
                chart,
                mut bindings,
                is_bar,
            } = self.sheet(
                attrs,
                mark,
                filters,
                ws_datasource.as_deref(),
                worksheet.and_then(|ws| ws.forecast.as_ref()),
            )?;
            let attrs = &chart.attrs.clone();
            let query = self.visual_query(
                attrs,
                &bindings,
                filters,
                worksheet.and_then(|worksheet| worksheet.forecast.as_ref()),
            )?;
            if let Some(query) = &query {
                page_datasources.insert(query.datasource.clone());
            }
            let unavailable = self.unavailable(&bindings, query.as_ref());
            let query = query.filter(|_| unavailable.is_none());
            let drawing = chart.draw(&mut bindings);
            let mut roles = bindings.roles;
            let forecast = self.forecast(
                worksheet
                    .and_then(|worksheet| worksheet.forecast.as_ref())
                    .filter(|_| unavailable.is_none()),
                ws_datasource.as_deref(),
                &mut roles,
            )?;
            let kind = match drawing.kind {
                _ if forecast.is_some() => "line".to_owned(),
                _ if is_bar => bar_kind(&roles).to_owned(),
                Some(kind) => kind.to_owned(),
                None => self.visual_kind(mark, attrs, &roles)?,
            };
            let geometry = Self::geometry(&zone.attrs, normalized)?;
            let title = display_title(
                &attrs.attr("title").or(&EMPTY).text()?,
                &reference,
                &self.lookups.parameter_values,
                |source, name| self.lookups.caption(source, name),
            );
            let liveness = self.liveness(&kind, &geometry, filters);
            let role_labels =
                self.role_labels(&roles, &bindings.projections, ws_datasource.as_deref());
            let (format, mut role_formats) = self.visual_format(
                &kind,
                &roles,
                &bindings.projections,
                ws_datasource.as_deref(),
                attrs,
            );
            role_formats.extend(self.code_formats(
                &roles,
                &bindings.projections,
                ws_datasource.as_deref(),
            ));
            let visual = Visual {
                image: None,
                name,
                sheet: reference,
                kind,
                page: dashboard.name.clone(),
                title,
                roles,
                geometry,
                query,
                map_style: drawing.map_style,
                connect_by: drawing.connect_by,
                is_horizontal: drawing.is_horizontal,
                has_second_axis: drawing.has_second_axis,
                custom_spec: drawing.spec,
                forecast,
                liveness,
                format,
                role_formats,
                role_labels,
                unavailable,
            };
            page_visuals.push(self.presentation(&visual, &bindings.projections)?);
            aggregate_conditions.extend(self.aggregate_conditions(&visual));
            output.visuals.push(visual);
        }
        let mut navigations = Vec::new();
        for (index, zone) in dashboard.zones.iter().enumerate() {
            let content = parameter_text(
                &zone.attrs.attr("text_content").or(&EMPTY).text()?,
                |name| {
                    let known = self.lookups.parameter_display.contains_key(name);
                    let value = self.lookups.parameter_values.get(name).cloned();
                    value.or_else(|| known.then(String::new))
                },
                |source, name| self.lookups.caption(source, name),
            );
            let zone_type = zone_kind(zone)?;
            let image = zone.attrs.attr("dashboard_image");
            let page = self.button_page(zone, &output.pages)?;
            let button = zone.attrs.attr("button");
            let (kind, suffix, image) = match zone_type.as_str() {
                _ if page.is_some() => ("custom_visual", "button", None),
                "text" if !strip(&content).is_empty() => ("text_box", "text", None),
                "bitmap" | "web" if image.is_map() => {
                    let mut reference = Map::new();
                    for key in ["sha256", "content_type", "fit", "alt", "href"] {
                        if let Py::Str(value) = image.attr(key) {
                            reference.insert(key.into(), json!(value));
                        }
                    }
                    ("image", "image", Some(Value::Object(reference)))
                }
                _ => continue,
            };
            self.spend(1)?;
            let name = format!("{}::{suffix}_{index}", dashboard.name);
            let title = match page {
                Some(page) => {
                    let id = format!("{name}::open");
                    output.interactions.push(json!({
                        "name": id,
                        "source": name,
                        "target": page,
                        "kind": "page_navigation",
                        "data_role": "",
                        "values": [],
                    }));
                    navigations.push(json!({
                        "action_id": id,
                        "trigger_source_id": name,
                        "target_page_id": page,
                    }));
                    button.attr("label").or(button.attr("sheet")).text()?
                }
                None => strip(&content).to_owned(),
            };
            let visual = Visual {
                image,
                name,
                sheet: String::new(),
                kind: kind.to_owned(),
                page: dashboard.name.clone(),
                title,
                roles: Vec::new(),
                geometry: Self::geometry(&zone.attrs, normalized)?,
                query: None,
                map_style: None,
                connect_by: None,
                is_horizontal: false,
                has_second_axis: false,
                custom_spec: None,
                forecast: None,
                liveness: "decorative",
                format: None,
                role_formats: BTreeMap::new(),
                role_labels: BTreeMap::new(),
                unavailable: None,
            };
            page_visuals.push(self.presentation(&visual, &Projections::new())?);
            output.visuals.push(visual);
        }
        let (mut controls, interactions, mut conditions) =
            self.controls(dashboard, &sheets, normalized, &page_datasources)?;
        conditions.extend(aggregate_conditions);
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
        let mut actions = self.page_actions(dashboard, &output.visuals)?;
        let rules = std::mem::take(&mut actions.rules);
        output.add_actions(actions);
        for rule in &rules {
            for target in &rule.targets {
                self.spend(1)?;
                output.interactions.push(json!({
                    "name": format!("{}->{}", rule.id, target),
                    "source": rule.source,
                    "target": target,
                    "kind": rule.behavior,
                    "data_role": rule.field,
                    "values": [],
                }));
            }
        }
        output.presentation_pages.push(json!({
            "page_id": dashboard.name,
            "name": dashboard.name,
            "display_name": dashboard.title,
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
        let mut interactions = json!({
            "page_id": dashboard.name,
            "filters": conditions,
            "cross_filters": rules.iter().map(|rule| json!({
                "rule_id": rule.id,
                "source_visual_id": rule.source,
                "target_visual_ids": rule.targets,
                "behavior": rule.behavior,
            })).collect::<Vec<_>>(),
            "drills": drills,
        });
        if !navigations.is_empty() {
            interactions["navigations"] = navigations.into();
        }
        output.interaction_pages.push(interactions);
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
        let Sheet {
            chart,
            mut bindings,
            is_bar,
        } = self.sheet(
            &worksheet.attrs,
            &worksheet.mark,
            &worksheet.filters,
            ws_datasource.as_deref(),
            worksheet.forecast.as_ref(),
        )?;
        let attrs = &chart.attrs.clone();
        let query = self.visual_query(
            attrs,
            &bindings,
            &worksheet.filters,
            worksheet.forecast.as_ref(),
        )?;
        let unavailable = self.unavailable(&bindings, query.as_ref());
        let query = query.filter(|_| unavailable.is_none());
        let drawing = chart.draw(&mut bindings);
        let mut roles = bindings.roles;
        let forecast = self.forecast(
            worksheet
                .forecast
                .as_ref()
                .filter(|_| unavailable.is_none()),
            ws_datasource.as_deref(),
            &mut roles,
        )?;
        let kind = match drawing.kind {
            _ if forecast.is_some() => "line".to_owned(),
            _ if is_bar => bar_kind(&roles).to_owned(),
            Some(kind) => kind.to_owned(),
            None => self.visual_kind(&worksheet.mark, attrs, &roles)?,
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
            |source, name| self.lookups.caption(source, name),
        );
        let liveness = self.liveness(&kind, &geometry, &worksheet.filters);
        let role_labels = self.role_labels(&roles, &bindings.projections, ws_datasource.as_deref());
        let (format, mut role_formats) = self.visual_format(
            &kind,
            &roles,
            &bindings.projections,
            ws_datasource.as_deref(),
            attrs,
        );
        role_formats.extend(self.code_formats(
            &roles,
            &bindings.projections,
            ws_datasource.as_deref(),
        ));
        let name = self
            .page_ids
            .get(&worksheet.name)
            .unwrap_or(&worksheet.name);
        let visual = Visual {
            image: None,
            name: name.clone(),
            sheet: worksheet.name.clone(),
            kind,
            page: name.clone(),
            title,
            roles,
            geometry,
            query,
            map_style: drawing.map_style,
            connect_by: drawing.connect_by,
            is_horizontal: drawing.is_horizontal,
            has_second_axis: drawing.has_second_axis,
            custom_spec: drawing.spec,
            forecast,
            liveness,
            format,
            role_formats,
            role_labels,
            unavailable,
        };
        output.presentation_pages.push(json!({
            "page_id": name,
            "name": name,
            "display_name": worksheet.name,
            "visuals": [self.presentation(&visual, &bindings.projections)?],
        }));
        let drills = self.page_drills(name, std::iter::once(&visual), declared)?;
        Self::drill_interactions(&drills, output);
        output.interaction_pages.push(json!({
            "page_id": name,
            "filters": self.aggregate_conditions(&visual),
            "cross_filters": [],
            "drills": drills,
        }));
        output.visuals.push(visual);
        let page = Dashboard {
            name: name.clone(),
            title: worksheet.name.clone(),
            source: worksheet.name.clone(),
            is_sheet: true,
            attrs: EMPTY_MAP.clone(),
            zones: Vec::new(),
        };
        let actions = self.page_actions(&page, &output.visuals)?;
        output.add_actions(actions);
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
        normalized: Option<(f64, f64)>,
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
        for dashboard in &self.pages {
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
        let standalone: Vec<&Worksheet> = request
            .worksheets
            .iter()
            .filter(|worksheet| {
                !placed.contains(&worksheet.name) && !worksheet.attrs.attr("hidden_window").truthy()
            })
            .collect();
        let mut output = Output {
            pages: self
                .pages
                .iter()
                .map(|page| page.name.clone())
                .chain(
                    standalone
                        .iter()
                        .filter_map(|worksheet| self.page_ids.get(&worksheet.name).cloned()),
                )
                .collect(),
            ..Output::default()
        };
        for dashboard in &self.pages {
            self.dashboard(dashboard, &declared, &mut output)?;
        }
        for worksheet in standalone {
            self.standalone(worksheet, &declared, &mut output)?;
        }
        let pages = &output.pages;
        for (index, action) in request.actions.iter().enumerate() {
            let is_lost = as_list(action.attrs.attr("navigation_targets"))?
                .iter()
                .filter_map(|name| self.page_ids.get(name))
                .any(|page| !pages.contains(page));
            if is_lost {
                output.actions.insert(index, Some(NAVIGATION_ACTION));
            }
        }
        output.interactions.retain(|interaction| {
            interaction["kind"] != "page_navigation"
                || interaction["target"]
                    .as_str()
                    .is_some_and(|page| pages.contains(page))
        });
        let capabilities = self.capabilities(&output)?;
        let mut filters = Vec::new();
        for visual in &output.visuals {
            let Some(query) = &visual.query else {
                continue;
            };
            for (index, predicate) in query.filters.iter().enumerate() {
                self.spend(1)?;
                if predicate.is_aggregate() {
                    continue;
                }
                let mut target = predicate.target.clone();
                if target["entity"] == "" {
                    target["entity"] = json!(query.datasource);
                }
                let mut filter = json!({
                    "name": format!("{}::filter_{index}", visual.name),
                    "target": target,
                    "operator": predicate.op,
                    "values": predicate.values,
                    "applies_to": [format!("visual:{}", visual.name)],
                });
                if predicate.context {
                    filter["context"] = json!(true);
                }
                filters.push(filter);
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

fn story_points(dashboard: &Dashboard) -> Vec<&Py> {
    dashboard
        .zones
        .iter()
        .filter_map(|zone| match zone.attrs.attr("story_points") {
            Py::List(points) => Some(points),
            _ => None,
        })
        .flatten()
        .collect()
}

fn story_pages(request: &Request) -> Result<Vec<Dashboard>> {
    let text = |value: &str| Py::Str(value.to_owned());
    let mut pages = Vec::new();
    for dashboard in &request.dashboards {
        let points = story_points(dashboard);
        if points.is_empty() {
            pages.push(dashboard.clone());
        }
        for (index, point) in points.into_iter().enumerate() {
            let position = index + 1;
            let caption = point.attr("caption").or(&EMPTY).text()?;
            let title = match strip(&caption) {
                "" => format!("{} {position}", dashboard.name),
                caption => caption.to_owned(),
            };
            let sheet = point.attr("sheet").or(&EMPTY).text()?;
            let name = format!("{}{STORY_POINT}{position}", dashboard.name);
            if let Some(captured) = request.dashboards.iter().find(|item| item.name == sheet) {
                pages.push(Dashboard {
                    name,
                    title,
                    ..captured.clone()
                });
                continue;
            }
            let is_sheet = request.worksheets.iter().any(|item| item.name == sheet);
            let mut attrs = vec![(
                text("type"),
                text(if is_sheet { "worksheet" } else { "text" }),
            )];
            if !is_sheet {
                attrs.push((text("text_content"), text(&title)));
            }
            for (key, value) in [("x", "0"), ("y", "0"), ("w", "1000"), ("h", "700")] {
                attrs.push((text(key), Py::Int(value.to_owned())));
            }
            pages.push(Dashboard {
                name,
                title,
                source: sheet.clone(),
                is_sheet,
                attrs: EMPTY_MAP.clone(),
                zones: vec![Zone {
                    name: Py::Str(sheet),
                    attrs: Py::Map(attrs),
                }],
            });
        }
    }
    Ok(pages)
}

fn action_kind(attrs: &Py) -> Result<&'static str> {
    let command = attrs.attr("command").or(&EMPTY).text()?;
    let raw = lower(&attrs.attr("type").or(&EMPTY).text()?);
    Ok(
        match attrs.attr("action_kind").or(&EMPTY).text()?.as_str() {
            "parameter" => "parameter",
            "set" => "set",
            "navigation" => "navigation",
            _ if command == "tsc:tsl-filter" || raw == "filter" => "filter",
            _ if attrs.attr("target_url").truthy() => "url",
            _ if command == "tsc:brush" || raw == "highlight" => "highlight",
            _ => "",
        },
    )
}

fn action_label(action: &Action) -> Result<String> {
    let caption = action.attrs.attr("caption").or(&EMPTY).text()?;
    Ok(match strip(&caption) {
        "" => action.name.clone(),
        caption => caption.to_owned(),
    })
}

fn numbered(id: &str, position: usize) -> String {
    if position == 0 {
        id.to_owned()
    } else {
        format!("{id}_{position}")
    }
}

fn mark_detail(visual: &Visual) -> Vec<String> {
    let groups = visual.query.iter().flat_map(|query| &query.group_by);
    groups
        .filter_map(|group| match group["kind"].as_str()? {
            "field_ref" => Some(format!("field:{}", group["name"].as_str()?)),
            _ => Some(format!("part:{}", group["children"][0]["name"].as_str()?)),
        })
        .filter(|detail| {
            let mut roles = visual.roles.iter();
            detail.starts_with("part:") || roles.any(|(_, reference)| reference == detail)
        })
        .collect()
}

fn datasource_of(visual: &Visual) -> &str {
    visual
        .query
        .as_ref()
        .map_or("", |query| query.datasource.as_str())
}

fn is_aggregate_filter(filter: &SourceFilter) -> Result<bool> {
    let kind = filter.attrs.attr("filter_kind").or(&EMPTY).text()?;
    let chooses_members = kind.is_empty()
        && text::pill_prefixes(&filter.name)
            .first()
            .is_some_and(|prefix| {
                matches!(prefix.as_str(), "attr" | "usr")
                    || pill_operation(prefix).is_some()
                    || is_statistic(prefix)
            });
    Ok(chooses_members || kind == "aggregate")
}

fn instance(pill: &str) -> &str {
    let pill = strip(pill);
    pill.rsplit_once("].[")
        .map_or(pill, |(_, field)| field)
        .trim_matches(['[', ']'])
}

fn zone_kind(zone: &Zone) -> Result<String> {
    Ok(lower(
        &zone
            .attrs
            .attr("type-v2")
            .or(zone.attrs.attr("type"))
            .or(&EMPTY)
            .text()?,
    ))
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

    pub(super) fn tagged(value: Value) -> Value {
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

    pub(super) fn request(worksheet_attrs: Value, zone_attrs: Value, filter_attrs: Value) -> Value {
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
    fn unselected_controls_target_the_logical_field() {
        let target = |values: Value, field: &str| {
            let mut input = request(
                json!({"columns": ["[ds].[none:Region:nk]"], "rows": ["[ds].[sum:Sales:qk]"], "datasources": ["ds"]}),
                json!({"x": 10, "y": 20, "w": 300, "h": 200, "type-v2": "worksheet"}),
                json!({"operator": "in", "values": ["East"]}),
            );
            input["dashboards"][0]["attributes"] =
                tagged(json!({"controls": [{"field": field, "values": values}]}));
            compile(&input).unwrap()["interaction_pages"][0]["filters"][0]["target_field"].clone()
        };
        assert_eq!(target(json!(["(All)"]), "yr:Order Date:ok"), "Order Date");
        assert_eq!(target(json!([]), "yr:Order Date:ok"), "Order Date");
        assert_eq!(
            target(json!([2024]), "yr:Order Date:ok"),
            "yr:Order Date:ok"
        );
        assert_eq!(target(json!(["East"]), "none:Region:nk"), "Region");
    }

    #[test]
    fn forecast_columns_stay_out_of_semantic_bindings() {
        let mut input = request(
            json!({"columns": ["[ds].[tmn:Order Date:qk]"], "rows": ["[ds].[sum:Sales:qk]"], "datasources": ["ds"]}),
            json!({"x": 10, "y": 20, "w": 300, "h": 200, "type-v2": "worksheet"}),
            json!({"operator": "in", "values": ["East"]}),
        );
        input["worksheets"][0]["forecast"] =
            tagged(json!({"enabled": true, "period": "month", "confidence_level": 95}));
        let output = compile(&input).unwrap();
        let visual = &output["visuals"][0];
        assert_eq!(visual["forecast"]["horizon"], 12);
        assert_eq!(visual["data_roles"]["color"], "field:Forecast Indicator");
        assert_eq!(visual["data_roles"]["upper_bound"], "field:Forecast Upper");
        let names: Vec<_> = output["presentation_pages"][0]["visuals"][0]["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|binding| binding["field_name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Order Date", "Sales"]);
    }

    #[test]
    fn forecasts_over_whole_numbers_keep_only_the_history() {
        let mut input = request(
            json!({"columns": ["[ds].[none:Season:qk]"], "rows": ["[ds].[sum:Sales:qk]"], "datasources": ["ds"]}),
            json!({"x": 10, "y": 20, "w": 300, "h": 200, "type-v2": "worksheet"}),
            json!({}),
        );
        input["datasources"][0]["fields"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "[Season]", "attributes": tagged(json!({"datatype": "integer"})), "unnamed": []}));
        input["worksheets"][0]["forecast"] = tagged(json!({"enabled": true, "period": "month"}));
        input["worksheets"][0]["mark"] = json!("Automatic");
        let output = compile(&input).unwrap();
        let visual = &output["visuals"][0];
        assert!(visual["forecast"].is_null());
        assert_eq!(visual["kind"], "line");
        assert!(visual["data_roles"].get("upper_bound").is_none());
        assert_eq!(visual["query"]["group_by"][0]["name"], "Season");
        assert!(
            output["capabilities"]
                .to_string()
                .contains(UNDATED_FORECAST)
        );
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

    fn aggregate_filter(pill: &str, operator: &str, values: Value, sheet: Value) -> Value {
        let mut attrs = json!({
            "rows": ["none:Region:nk"],
            "columns": ["sum:Sales:qk"],
            "datasources": ["ds"],
        });
        for (key, value) in sheet.as_object().unwrap() {
            attrs[key] = value.clone();
        }
        let mut input = request(
            attrs,
            json!({"type-v2": "worksheet"}),
            json!({"filter_kind": "aggregate", "class": "quantitative", "operator": operator, "values": values}),
        );
        input["filters"][0]["name"] = json!(format!("[ds].[{pill}]"));
        input["model"]["metrics"] = json!([
            {"name": "Sales", "aggregation": "sum", "entity": "ds"},
            {"name": "Ratio", "aggregation": "", "entity": "ds"},
            {"name": "Share", "aggregation": "", "entity": "ds"},
        ]);
        input["calculations"] = json!([
            {"name": "[Ratio]", "attributes": tagged(json!({"formula": "SUM([Sales]) / 2"})),
             "grouped": false, "classification": {"supported": true, "reason": ""}},
            {"name": "[Share]", "attributes": tagged(json!({"formula": "SUM([Sales]) / TOTAL (SUM([Sales]))"})),
             "grouped": false, "classification": {"supported": true, "reason": ""}},
        ]);
        let fields = input["datasources"][0]["fields"].as_array_mut().unwrap();
        for name in ["[Ratio]", "[Share]"] {
            fields.push(json!({"name": name, "attributes": tagged(json!({})), "unnamed": []}));
        }
        compile(&input).unwrap()
    }

    fn filter_notice(output: &Value) -> Value {
        output["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|capability| capability["kind"] == "filter")
            .unwrap()["reason"]
            .clone()
    }

    #[test]
    fn aggregate_filters_run_after_grouping() {
        let output = aggregate_filter("sum:Sales:qk", "between", json!([1000, 2000.5]), json!({}));
        assert_eq!(filter_notice(&output), "");
        assert_eq!(output["filters"], json!([]));
        let sales = expression("measure_ref", "Sales", "");
        assert_eq!(
            output["visuals"][0]["query"]["filters"],
            json!([
                {"op": "is_not_null", "expression": sales, "values": []},
                {"op": "gte", "expression": sales, "values": [["integer", "1000"]]},
                {"op": "lte", "expression": sales, "values": [["decimal", "2000.5"]]},
            ])
        );
        let conditions: Vec<_> = output["interaction_pages"][0]["filters"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|condition| condition["scope"] == "visual")
            .collect();
        assert_eq!(conditions.len(), 3);
        assert_eq!(conditions[1]["target_field"], "measure:ds.Sales");
        assert_eq!(conditions[1]["operator"], "greater_than_or_equals");
        assert_eq!(conditions[1]["target_visual_ids"], json!(["Dash::Sheet"]));
        let other = |pill: &str| {
            let output = aggregate_filter(pill, "gte", json!([5]), json!({}));
            assert_eq!(filter_notice(&output), "", "{pill}");
            output["interaction_pages"][0]["filters"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["target_field"]
                .clone()
        };
        assert_eq!(other("avg:Sales:qk"), "aggregate:avg:ds.Sales");
        assert_eq!(other("ctd:Region:qk"), "aggregate:count_distinct:ds.Region");
        assert_eq!(other("usr:Ratio:qk"), "measure:ds.Ratio");
    }

    #[test]
    fn aggregate_filters_that_would_change_the_result_keep_a_notice() {
        let refused = |pill: &str, values: Value, sheet: Value| {
            let output = aggregate_filter(pill, "gte", values, sheet.clone());
            assert_eq!(filter_notice(&output), AGGREGATED_FILTER, "{pill} {sheet}");
            assert_eq!(output["visuals"][0]["query"]["filters"], json!([]));
            assert_eq!(output["filters"], json!([]));
        };
        for pill in [
            "usr:Share:qk",
            "med:Sales:qk",
            "pcto:sum:Sales:qk",
            "usr:Missing:qk",
        ] {
            refused(pill, json!([5]), json!({}));
        }
        refused("min:Region:qk", json!(["2024-01-01"]), json!({}));
        for sheet in [
            json!({"mixed_detail": true}),
            json!({"unread_pills": ["none:City:nk"]}),
            json!({"encodings": {"color": ["attr:Region:nk"]}}),
            json!({"encodings": {"text": ["usr:Share:qk"]}}),
            json!({"datasources": ["ds", "other"]}),
        ] {
            refused("sum:Sales:qk", json!([5]), sheet);
        }
        let kept = aggregate_filter(
            "sum:Sales:qk",
            "gte",
            json!([5]),
            json!({"unread_pills": ["none:Region:nk", "sum:Sales:qk"]}),
        );
        assert_eq!(filter_notice(&kept), "");
    }

    fn action_request(action: Value) -> Value {
        let mut input = request(
            json!({"rows": ["none:Region:nk"], "columns": ["sum:Sales:qk"], "datasources": ["ds"]}),
            json!({"type-v2": "worksheet"}),
            json!({}),
        );
        let mut other = input["worksheets"][0].clone();
        other["name"] = json!("Other");
        input["worksheets"].as_array_mut().unwrap().push(other);
        input["dashboards"][0]["zones"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "Other", "attributes": tagged(json!({"type-v2": "worksheet"}))}));
        input["datasources"][0]["fields"][0]["attributes"] =
            tagged(json!({"caption": "Area", "datatype": "string"}));
        input["model"]["parameters"] = json!([
            {"name": "Chosen", "is_set": true, "default": "empty"},
            {"name": "Zone", "is_set": false, "default": "filled"},
        ]);
        input["parameters"] = json!([{
            "name": "[Zone]",
            "attributes": tagged(json!({"value": "East", "allowed": ["East", "West"]})),
            "secured": false,
        }]);
        let mut attrs = json!({
            "source_dashboard": "Dash", "source_worksheet": "Sheet", "activation": "on-select",
        });
        for (key, value) in action.as_object().unwrap() {
            attrs[key] = value.clone();
        }
        input["actions"] = json!([{"name": "[Action1]", "attributes": tagged(attrs)}]);
        input
    }

    fn applied(output: &Value, kind: &str) -> Vec<Value> {
        output["interactions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| {
                item["kind"] == kind && item["name"].as_str().unwrap().contains("action_")
            })
            .cloned()
            .collect()
    }

    fn action_notice(output: &Value) -> Value {
        let capabilities = output["capabilities"].as_array().unwrap();
        let action = capabilities.iter().find(|item| item["kind"] == "action");
        action.unwrap()["reason"].clone()
    }

    #[test]
    fn filter_and_highlight_actions_reach_the_sheets_they_name() {
        let output = compile(&action_request(
            json!({"command": "tsc:tsl-filter", "command_target": "Dash"}),
        ))
        .unwrap();
        assert_eq!(action_notice(&output), "");
        let rules = applied(&output, "filter");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0]["source"], "Dash::Sheet");
        assert_eq!(rules[0]["target"], "Dash::Other");
        let elsewhere = compile(&action_request(
            json!({"command": "tsc:tsl-filter", "command_target": "Missing"}),
        ))
        .unwrap();
        assert_eq!(action_notice(&elsewhere), FILTER_ACTION);
        assert!(applied(&elsewhere, "filter").is_empty());
        let output = compile(&action_request(
            json!({"command": "tsc:brush", "command_field_captions": "Area"}),
        ))
        .unwrap();
        assert_eq!(action_notice(&output), "");
        let rules = applied(&output, "highlight");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0]["data_role"], "field:Region");
        let rule = &output["interaction_pages"][0]["cross_filters"][0];
        assert_eq!(rule["behavior"], "highlight");
        let output = compile(&action_request(
            json!({"command": "tsc:brush", "command_field_captions": "City"}),
        ))
        .unwrap();
        assert_eq!(action_notice(&output), HIGHLIGHT_ACTION);
        assert!(applied(&output, "highlight").is_empty());
        let unplaced = compile(&action_request(
            json!({"command": "tsc:tsl-filter", "source_worksheet": "Gone"}),
        ))
        .unwrap();
        assert_eq!(action_notice(&unplaced), UNPLACED_ACTION);
    }

    #[test]
    fn url_actions_keep_the_link_and_the_fields_that_fill_it() {
        let opened = |link: &str| {
            let output = compile(&action_request(json!({
                "caption": "Open", "target_url": link, "url_escape": true, "activation": "explicitly",
            })))
            .unwrap();
            (action_notice(&output), applied(&output, "open_url"))
        };
        let (notice, actions) =
            opened("https://example.test/a?q=<[ds].[none:Region:nk]>&again=<Area>");
        assert_eq!(notice, "");
        assert_eq!(actions[0]["source"], "Dash::Sheet");
        let values: Vec<_> = actions[0]["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value[1].as_str().unwrap())
            .collect();
        assert_eq!(
            values,
            [
                "Open",
                "menu",
                "https://example.test/a?q=",
                "encoded:field:Region",
                "&again=",
                "encoded:field:Region",
                "",
            ]
        );
        for link in [
            "javascript:alert(1)",
            "https://<Area>.example.test/",
            "https://example.test<Area>",
            "https://example.test/<[Parameters].[Zone]>",
            "https://example.test/<SUM(Sales)>",
            "https://example.test/<City>",
            "https://example.test/<Area",
        ] {
            let (notice, actions) = opened(link);
            assert_eq!(notice, URL_ACTION, "{link}");
            assert!(actions.is_empty());
        }
    }

    #[test]
    fn parameter_and_set_actions_read_the_selected_mark() {
        let changed = |pill: &str, extra: Value| {
            let mut action = json!({
                "action_kind": "parameter",
                "param_source_field": pill,
                "param_target_parameter": "[Parameters].[Zone]",
            });
            for (key, value) in extra.as_object().unwrap() {
                action[key] = value.clone();
            }
            let output = compile(&action_request(action)).unwrap();
            (action_notice(&output), applied(&output, "set_parameter"))
        };
        let (notice, actions) = changed(
            "[ds].[none:Region:nk]",
            json!({"clear_option": "set-value", "clear_value": "s:\"West\""}),
        );
        assert_eq!(notice, "");
        assert_eq!(actions[0]["data_role"], "parameter:Zone");
        assert_eq!(
            actions[0]["values"],
            json!([
                ["string", "[Action1]"],
                ["string", "select"],
                ["string", "field:Region"],
                ["string", "West"],
                ["string", "East"],
                ["string", "West"],
            ])
        );
        let (notice, actions) = changed("[ds].[sum:Sales:qk]", json!({}));
        assert_eq!(notice, "");
        assert_eq!(actions[0]["values"][2][1], "measure:Sales");
        for (pill, extra) in [
            ("[ds].[avg:Sales:qk]", json!({})),
            ("[other].[none:Region:nk]", json!({})),
            ("[ds].[none:City:nk]", json!({})),
            ("[ds].[none:Region:nk]", json!({"aggregation": "count"})),
            ("[ds].[none:Region:nk]", json!({"activation": "on-hover"})),
        ] {
            let (notice, actions) = changed(pill, extra);
            assert_ne!(notice, "", "{pill}");
            assert!(actions.is_empty());
        }
        let selected = |clear: &str| {
            let output = compile(&action_request(json!({
                "action_kind": "set",
                "param_target_group": "[ds].[Chosen]",
                "param_selection_clear_set_option": clear,
                "set_field": "Region",
                "set_mode": "assign",
            })))
            .unwrap();
            (action_notice(&output), applied(&output, "set_members"))
        };
        let (notice, actions) = selected("exclude-all");
        assert_eq!(notice, "");
        assert_eq!(actions[0]["data_role"], "parameter:Chosen");
        assert_eq!(actions[0]["values"][2][1], "field:Region");
        let (notice, actions) = selected("include-all");
        assert_eq!(notice, SET_ACTION);
        assert!(actions.is_empty());
    }

    #[test]
    fn navigation_actions_open_a_migrated_page() {
        let mut input = action_request(
            json!({"action_kind": "navigation", "navigation_targets": ["Detail", "false"]}),
        );
        input["dashboards"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "Detail", "attributes": tagged(json!({})), "zones": []}));
        let output = compile(&input).unwrap();
        assert_eq!(action_notice(&output), "");
        assert_eq!(applied(&output, "page_navigation")[0]["target"], "Detail");
        let hidden = compile(&action_request(
            json!({"action_kind": "navigation", "navigation_targets": ["Other"]}),
        ))
        .unwrap();
        assert_eq!(action_notice(&hidden), NAVIGATION_ACTION);
        assert!(applied(&hidden, "page_navigation").is_empty());
    }

    #[test]
    fn story_points_become_ordered_pages() {
        let mut input = action_request(json!({"command": "tsc:tsl-filter"}));
        let points = json!([
            {"id": "1", "caption": "Start here", "sheet": "Dash", "has_changes": false},
            {"id": "2", "caption": "", "sheet": "Other", "has_changes": true},
            {"id": "3", "caption": "The end", "sheet": "", "has_changes": false},
        ]);
        let board = json!({"type-v2": "flipboard", "story_points": points});
        input["dashboards"].as_array_mut().unwrap().push(json!({
            "name": "Tale",
            "attributes": tagged(json!({})),
            "zones": [{"name": "", "attributes": tagged(board)}],
        }));
        let output = compile(&input).unwrap();
        let pages: Vec<_> = output["presentation_pages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|page| {
                let visuals = page["visuals"].as_array().unwrap();
                (
                    page["name"].clone(),
                    page["display_name"].clone(),
                    visuals[0]["visual_id"].clone(),
                )
            })
            .collect();
        let expected =
            |name: &str, title: &str, visual: &str| (json!(name), json!(title), json!(visual));
        assert_eq!(
            pages,
            [
                expected("Dash", "Dash", "Dash::Sheet"),
                expected("Tale::point_1", "Start here", "Tale::point_1::Sheet"),
                expected("Tale::point_2", "Tale 2", "Tale::point_2::Other"),
                expected("Tale::point_3", "The end", "Tale::point_3::text_0"),
            ]
        );
        let rules = applied(&output, "filter");
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[1]["source"], "Tale::point_1::Sheet");
        let notices: Vec<_> = output["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["status"] != "supported")
            .map(|item| item["reason"].as_str().unwrap())
            .collect();
        assert_eq!(notices, [STORY_CHANGES]);
        input["dashboards"][1]["zones"][0]["attributes"] = tagged(json!({"type-v2": "flipboard"}));
        let unread = compile(&input).unwrap();
        let has_notice = unread["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["reason"] == "stories are not migrated");
        assert!(has_notice);
    }

    #[test]
    fn measure_names_filters_choose_the_measures_of_a_text_table() {
        let shown = |members: Value, operator: &str| {
            let mut input = request(
                json!({
                    "rows": ["[ds].[none:Region:nk]"],
                    "columns": ["[ds].[:Measure Names]"],
                    "encodings": {"text": ["[ds].[Multiple Values]"]},
                    "datasources": ["ds"],
                }),
                json!({"type-v2": "worksheet"}),
                json!({"operator": operator, "values": members}),
            );
            input["filters"][0]["name"] = json!("[ds].[:Measure Names]");
            input["worksheets"][0]["mark"] = json!("text");
            let output = compile(&input).unwrap();
            let roles = output["visuals"][0]["data_roles"].clone();
            (filter_notice(&output), roles, output)
        };
        let (notice, _, output) = shown(json!(["[ds].[max:Sales:qk]"]), "in");
        assert_eq!(notice, "");
        assert_eq!(
            output["visuals"][0]["query"]["select"][1]["aggregation"],
            "max"
        );
        let members = json!(["[ds].[sum:Sales:qk]", "[ds].[avg:Sales:qk]"]);
        let (notice, roles, output) = shown(members, "in");
        assert_eq!(notice, "");
        assert_eq!(output["visuals"][0]["kind"], "table");
        assert_eq!(
            roles,
            json!({
                "y_axis": "field:Region",
                "label": "measure:Sales",
                "label_2": "measure:Sales__avg",
            })
        );
        assert_eq!(
            output["visuals"][0]["query"]["select"][2]["aggregation"],
            "avg"
        );
        for (members, operator) in [
            (json!(["[ds].[sum:Sales:qk]"]), "not_in"),
            (json!(["[ds].[std:Sales:qk]"]), "in"),
            (json!(["[ds].[pcto:sum:Sales:qk]"]), "in"),
            (json!(["[ds].[sum:Missing:qk]"]), "in"),
        ] {
            let (notice, roles, _) = shown(members, operator);
            assert_ne!(notice, "");
            assert_eq!(roles, json!({"y_axis": "field:Region"}));
        }
    }

    #[test]
    fn names_with_a_colon_stay_whole() {
        for (pill, name, prefixes) in [
            ("[ds].[avg:F: Rate (%):qk:1]", "F: Rate (%)", 1),
            ("pcto:sum:F: Rate:qk", "F: Rate", 2),
            ("[ds].[sum:Sales:qk:2]", "Sales", 1),
        ] {
            assert_eq!(logical(pill), name);
            assert_eq!(text::pill_prefixes(pill).len(), prefixes);
        }
    }

    #[test]
    fn sorts_follow_a_projected_measure_or_the_dimension_order() {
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
        let by_dimensions = |names: &[&str]| -> Value {
            names
                .iter()
                .map(|name| json!({"expression": expression("field_ref", name, ""), "direction": "asc"}))
                .collect()
        };
        assert_eq!(
            sorted(&attrs),
            json!([{
                "expression": expression("measure_ref", "Sales", ""), "direction": "desc"
            }])
        );
        let mut average = expression("agg", "avg", "");
        average["children"] = json!([expression("field_ref", "Sales", "")]);
        attrs["sorts"][0]["using"] = json!("[ds].[avg:Sales:qk]");
        assert_eq!(
            sorted(&attrs),
            json!([{"expression": average, "direction": "desc"}])
        );
        for target in ["[other].[sum:Sales:qk]", "[ds].[sum:Missing:qk]"] {
            attrs["sorts"][0]["using"] = json!(target);
            assert_eq!(sorted(&attrs), by_dimensions(&["Region"]));
        }
        attrs["sorts"][0]["using"] = json!("[ds].[sum:Sales:qk]");
        attrs["rows"] = json!(["none:Region:nk", "none:City:nk"]);
        let descending = |key: Value, names: &[&str]| -> Value {
            let mut keys = by_dimensions(names);
            keys.as_array_mut()
                .unwrap()
                .insert(0, json!({"expression": key, "direction": "desc"}));
            keys
        };
        let sales = expression("measure_ref", "Sales", "");
        let mut total = expression("lod", "exclude", "");
        total["children"] = json!([sales, expression("field_ref", "City", "")]);
        assert_eq!(sorted(&attrs), descending(sales, &["Region", "City"]));
        attrs["sorts"][0]["kind"] = json!("computed");
        assert_eq!(
            sorted(&attrs),
            descending(total.clone(), &["Region", "City"])
        );
        attrs["sorts"][0]["kind"] = json!("shelf");
        attrs["rows"] = json!(["none:Region:nk"]);
        attrs["columns"] = json!(["none:City:nk"]);
        assert_eq!(sorted(&attrs), descending(total, &["Region", "City"]));
        attrs["columns"] = json!([]);
        attrs["rows"] = json!(["none:Region:nk", "none:City:nk"]);
        attrs["sorts"] =
            json!([{"kind": "alphabetic", "direction": "DESC", "column": "[ds].[none:City:nk]"}]);
        let mut expected = by_dimensions(&["Region", "City"]);
        expected[1]["direction"] = json!("desc");
        assert_eq!(sorted(&attrs), expected);
    }

    fn sheet_with(columns: Value, sheet: Value) -> Value {
        let mut attrs = json!({
            "rows": ["[ds].[none:Region:nk]"],
            "columns": columns,
            "datasources": ["ds"],
        });
        for (key, value) in sheet.as_object().unwrap() {
            attrs[key] = value.clone();
        }
        let mut input = request(attrs, json!({"type-v2": "worksheet"}), json!({}));
        input["worksheets"][0]["filters"] = json!([]);
        input["model"]["metrics"] = json!([
            {"name": "Sales", "aggregation": "sum", "entity": "ds"},
            {"name": "Discount", "aggregation": "avg", "entity": "ds"},
            {"name": "Spread", "aggregation": "include", "entity": "ds"},
            {"name": "By Region", "aggregation": "lod", "entity": "ds"},
            {"name": "By Customer", "aggregation": "lod", "entity": "ds"},
            {"name": "Without Region", "aggregation": "lod", "entity": "ds"},
        ]);
        let fields = input["datasources"][0]["fields"].as_array_mut().unwrap();
        fields.extend(
            ["[Discount]", "[Day]", "[Customer]"]
                .map(|name| json!({"name": name, "attributes": tagged(json!({})), "unnamed": []})),
        );
        input["calculations"] = [
            ("[Spread]", "{INCLUDE [Customer]: SUM([Sales])}"),
            ("[By Region]", "{ FIXED [Region] : SUM([Sales]) }"),
            (
                "[By Customer]",
                "{FIXED [Region], [Customer]: SUM([Sales])}",
            ),
            ("[Without Region]", "{EXCLUDE [Region]: SUM([Sales])}"),
        ]
        .map(|(name, formula)| {
            json!({"name": name, "attributes": tagged(json!({"formula": formula})),
                "grouped": false, "classification": {"supported": true, "reason": ""}})
        })
        .into_iter()
        .collect();
        input
    }

    fn sheet_notices(output: &Value) -> Vec<Value> {
        output["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["kind"] == "worksheet" && item["status"] == "unsupported")
            .map(|item| item["reason"].clone())
            .collect()
    }

    #[test]
    fn measure_values_without_a_filter_show_every_listed_measure() {
        let shown = |sheet: Value, members: Value| {
            let mut attrs = json!({
                "encodings": {"text": ["[ds].[Multiple Values]"]},
                "measure_values": members,
            });
            for (key, value) in sheet.as_object().unwrap() {
                attrs[key] = value.clone();
            }
            let input = sheet_with(json!(["[ds].[:Measure Names]"]), attrs);
            let output = compile(&input).unwrap();
            (
                output["visuals"][0]["data_roles"].clone(),
                sheet_notices(&output),
            )
        };
        let members = json!([
            "[ds].[sum:Sales:qk]",
            "[ds].[none:Sales:qk]",
            "[ds].[max:Discount:qk]",
        ]);
        let (roles, notices) = shown(json!({}), members);
        assert!(notices.is_empty());
        assert_eq!(
            roles,
            json!({
                "y_axis": "field:Region",
                "label": "measure:Sales",
                "label_2": "measure:Discount",
            })
        );
        let twice = json!(["[ds].[sum:Sales:qk]", "[ds].[min:Sales:qk]"]);
        let (roles, notices) = shown(json!({"unread_pills": ["min:Sales:qk"]}), twice.clone());
        assert!(notices.is_empty());
        assert_eq!(
            roles,
            json!({"y_axis": "field:Region", "label": "measure:Sales"})
        );
        let (roles, _) = shown(json!({"unread_pills": ["sum:Sales:qk"]}), twice.clone());
        assert_eq!(roles["label"], "measure:Sales");
        let elsewhere = json!({
            "columns": ["[ds].[Multiple Values]"],
            "encodings": {},
        });
        for (sheet, members) in [
            (json!({}), json!([])),
            (json!({}), json!(["[ds].[sum:Missing:qk]"])),
            (json!({}), json!(["[other].[sum:Sales:qk]"])),
        ] {
            let (_, notices) = shown(sheet, members);
            assert_eq!(notices, [json!(LISTED_MEASURES)]);
        }
        let (roles, notices) = shown(elsewhere, json!(["[ds].[sum:Sales:qk]"]));
        assert!(notices.is_empty());
        assert_eq!(
            roles,
            json!({"x_axis": "measure:Sales", "y_axis": "field:Region"})
        );
        let (_, notices) = shown(json!({}), json!(["[ds].[std:Sales:qk]"]));
        assert_eq!(notices, [json!(PILL_AGGREGATION)]);
    }

    #[test]
    fn titles_and_labels_show_captions_and_never_internal_names() {
        let mut input = request(json!({}), json!({"type-v2": "worksheet"}), json!({}));
        input["datasources"][0]["fields"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "[Calculation_7]", "attributes": tagged(json!({"caption": "Margin"})), "unnamed": []}));
        let input = Request::parse(&input).unwrap();
        let lookups = Lookups::build(&input).unwrap();
        let values = HashMap::from([("Zone".to_owned(), "East".to_owned())]);
        for (raw, fallback, expected) in [
            ("<[Parameters].[Zone]>", "Sheet", "East"),
            ("<[ds].[none:Region:nk]>", "Sheet", "Sheet"),
            ("Total [Zone]  by\n x", "", "Total East by x"),
            (
                "Top: <[ds].[usr:Calculation_7:qk:3]>",
                "Sheet",
                "Top: Margin",
            ),
            ("By <[gone].[yr:Calculation_7:ok]>", "", "By Margin"),
            ("none:Calculation_7:nk", "", "Margin"),
        ] {
            let title = display_title(raw, fallback, &values, |source, name| {
                lookups.caption(source, name)
            });
            assert_eq!(title, expected);
        }
        assert_eq!(
            lookups.shown_name("", "measure:ds.Calculation_7", "ds.Calculation_7"),
            "Margin"
        );
        for (raw, expected) in [
            ("0.050000000000000003", "0.05"),
            ("-0.40000000000000002", "-0.4"),
            ("0.05", "0.05"),
            ("2024.01.02.03.04.05.06", "2024.01.02.03.04.05.06"),
            ("12345678901234567890", "12345678901234567890"),
        ] {
            assert_eq!(short_number(raw), expected);
        }
    }

    #[test]
    fn dashboard_buttons_open_a_migrated_page() {
        let with_button = |button: Value| {
            let mut input = request(
                json!({"rows": ["[ds].[none:Region:nk]"], "datasources": ["ds"]}),
                json!({"type-v2": "worksheet"}),
                json!({}),
            );
            input["dashboards"][0]["attributes"] = tagged(json!({}));
            input["dashboards"][0]["zones"]
                .as_array_mut()
                .unwrap()
                .push(json!({"name": "9", "attributes": tagged(json!({"type": "dashboard-object", "button": button}))}));
            input["dashboards"]
                .as_array_mut()
                .unwrap()
                .push(json!({"name": "Detail", "attributes": tagged(json!({})), "zones": []}));
            compile(&input).unwrap()
        };
        let output = with_button(json!({"opens_sheet": true, "sheet": "Detail", "label": "More"}));
        let visual = &output["visuals"][1];
        assert_eq!(visual["kind"], "custom_visual");
        assert_eq!(visual["title"], "More");
        assert!(visual["query"].is_null());
        let rule = output["interactions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["kind"] == "page_navigation")
            .unwrap();
        assert_eq!(rule["source"], visual["name"]);
        assert_eq!(rule["target"], "Detail");
        assert_eq!(
            output["interaction_pages"][0]["navigations"][0],
            json!({"action_id": rule["name"], "trigger_source_id": visual["name"], "target_page_id": "Detail"})
        );
        assert!(output["interaction_pages"][1].get("navigations").is_none());
        let unnamed = with_button(json!({"opens_sheet": true, "sheet": "Detail", "label": null}));
        assert_eq!(unnamed["visuals"][1]["title"], "Detail");
        for (button, reason) in [
            (
                json!({"opens_sheet": true, "sheet": "Sheet", "label": null}),
                BUTTON_TARGET,
            ),
            (
                json!({"opens_sheet": true, "sheet": null, "label": null}),
                BUTTON_TARGET,
            ),
            (
                json!({"opens_sheet": false, "sheet": null, "label": null}),
                BUTTON_ACTION,
            ),
        ] {
            let output = with_button(button);
            assert_eq!(output["visuals"].as_array().unwrap().len(), 1);
            let has_notice = output["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["kind"] == "dashboard" && item["reason"] == reason);
            assert!(has_notice, "{reason}");
        }
    }

    #[test]
    fn a_pill_shows_its_own_aggregation() {
        for (pill, aggregation) in [
            ("sum:Sales:qk", Value::Null),
            ("min:Sales:qk", json!("min")),
            ("max:Sales:ok:1", json!("max")),
            ("med:Sales:qk", json!("median")),
            ("avg:Sales:qk:2", json!("avg")),
            ("ctd:Sales:qk", json!("count_distinct")),
            ("sum:Discount:qk", json!("sum")),
            ("avg:Discount:qk", json!("avg")),
            ("sum:Spread:qk", Value::Null),
            ("max:Spread:qk", json!("max")),
            ("max:By Region:qk", Value::Null),
            ("sum:By Region:qk", Value::Null),
            ("min:Without Region:qk", Value::Null),
            ("min:Day:qk", json!("min")),
        ] {
            let output =
                compile(&sheet_with(json!([format!("[ds].[{pill}]")]), json!({}))).unwrap();
            let query = &output["visuals"][0]["query"];
            assert_eq!(query["select"][0]["aggregation"], aggregation, "{pill}");
            assert_eq!(
                query["group_by"],
                json!([expression("field_ref", "Region", "")]),
                "{pill}"
            );
            let visual = &output["presentation_pages"][0]["visuals"][0];
            assert_eq!(visual["bindings"][0]["aggregation"], aggregation, "{pill}");
            assert!(visual.get("query_unavailable_reason").is_none());
            assert!(sheet_notices(&output).is_empty(), "{pill}");
        }
    }

    #[test]
    fn a_sheet_whose_numbers_cannot_be_calculated_is_unavailable() {
        for (columns, sheet, reason) in [
            (json!(["[ds].[std:Sales:qk]"]), json!({}), PILL_AGGREGATION),
            (json!(["[ds].[p95:Sales:qk]"]), json!({}), PILL_AGGREGATION),
            (json!(["[ds].[attr:Sales:qk]"]), json!({}), PILL_AGGREGATION),
            (
                json!(["[ds].[cnt:By Region:qk]"]),
                json!({}),
                PILL_AGGREGATION,
            ),
            (
                json!(["[ds].[pcto:sum:Sales:qk]"]),
                json!({}),
                PILL_TABLE_CALCULATION,
            ),
            (
                json!(["[ds].[sum:Sales:qk]"]),
                json!({"encodings": {"text": ["[ds].[cum:sum:Sales:qk:1]"]}}),
                PILL_TABLE_CALCULATION,
            ),
            (json!(["[ds].[sum:By Customer:qk]"]), json!({}), PILL_LOD),
            (json!(["[ds].[max:By Customer:qk]"]), json!({}), PILL_LOD),
            (
                json!(["[ds].[none:Sales:qk]"]),
                json!({"disaggregated": true}),
                PILL_ROWS,
            ),
            (
                json!(["[ds].[none:Sales:ok]", "[ds].[sum:Sales:qk]"]),
                json!({}),
                PILL_ROWS,
            ),
        ] {
            let output = compile(&sheet_with(columns.clone(), sheet)).unwrap();
            assert_eq!(output["visuals"][0]["query"], Value::Null, "{columns}");
            assert_eq!(
                output["presentation_pages"][0]["visuals"][0]["query_unavailable_reason"], reason,
                "{columns}"
            );
            assert_eq!(sheet_notices(&output), [reason], "{columns}");
        }
    }

    fn blended_sheet(sheet: Value) -> Value {
        let mut attrs = json!({"blended_sources": ["targets"]});
        for (key, value) in sheet.as_object().unwrap() {
            attrs[key] = value.clone();
        }
        let mut input = sheet_with(json!(["usr:Goal (Targets):qk"]), attrs);
        let metrics = input["model"]["metrics"].as_array_mut().unwrap();
        metrics.push(json!({"name": "Goal (Targets)", "aggregation": "blend", "entity": "ds"}));
        input["datasources"].as_array_mut().unwrap().push(json!({
            "name": "targets",
            "attributes": tagged(json!({})),
            "fields": [{"name": "[Kind]", "attributes": tagged(json!({"caption": "Region"})), "unnamed": []}],
        }));
        input["worksheets"][0]["filters"] = json!([0]);
        input
    }

    #[test]
    fn filters_of_a_blended_source_keep_their_own_entity() {
        let mut input = blended_sheet(json!({}));
        input["filters"][0]["name"] = json!("[targets].[none:Region:nk]");
        input["filters"][0]["attributes"] = tagged(json!({"operator": "in", "values": ["Base"]}));
        let output = compile(&input).unwrap();
        let query = &output["visuals"][0]["query"];
        assert_eq!(query["from_datasource"], "ds", "{output}");
        assert_eq!(query["select"][0]["expression"]["name"], "Goal (Targets)");
        let target = &query["filters"][0]["expression"];
        assert_eq!(
            (&target["entity"], &target["name"]),
            (&json!("targets"), &json!("Kind"))
        );
        assert_eq!(output["filters"][0]["target"]["entity"], "targets");
        assert!(sheet_notices(&output).is_empty());
    }

    #[test]
    fn blended_sheets_that_cannot_be_exact_say_why() {
        let choice = json!({"operator": "in", "values": ["Base"]});
        let range = json!({"filter_kind": "aggregate", "operator": "gte", "values": [1]});
        for (sheet, pill, filter, reason) in [
            (
                json!({"blend_unavailable": "dimension"}),
                "[ds].[none:Region:nk]",
                json!({}),
                BLENDED_DIMENSION,
            ),
            (
                json!({"blend_unavailable": "measure"}),
                "[ds].[none:Region:nk]",
                json!({}),
                BLENDED_MEASURE,
            ),
            (
                json!({"blend_unavailable": "link"}),
                "[ds].[none:Region:nk]",
                json!({}),
                BLENDED_LINK,
            ),
            (
                json!({"blend_unavailable": "unlinked"}),
                "[ds].[none:Region:nk]",
                json!({}),
                BLENDED_UNLINKED,
            ),
            (json!({}), "[ds].[sum:Sales:qk]", range, BLENDED_FILTER),
            (
                json!({"blended_sources": []}),
                "[targets].[none:Kind:nk]",
                choice,
                BLENDED_FILTER,
            ),
        ] {
            let mut input = blended_sheet(sheet);
            input["filters"][0]["name"] = json!(pill);
            input["filters"][0]["attributes"] = tagged(filter);
            let output = compile(&input).unwrap();
            assert_eq!(output["visuals"][0]["query"], Value::Null, "{reason}");
            assert_eq!(sheet_notices(&output), [reason]);
        }
    }

    #[test]
    fn a_field_never_reads_the_measure_of_the_same_name_in_another_source() {
        let mut input = sheet_with(
            json!(["[ds].[none:Discount:ok]"]),
            json!({"encodings": {"text": ["[ds].[sum:Sales:qk]"]}}),
        );
        for metric in input["model"]["metrics"].as_array_mut().unwrap() {
            metric["entity"] = json!("other");
        }
        let output = compile(&input).unwrap();
        let total = output["visuals"][0]["query"]["select"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["expression"]["name"] == "Sales")
            .unwrap();
        assert_eq!(total["expression"]["kind"], "field_ref", "{output}");
        assert_eq!(total["aggregation"], "sum");
    }

    #[test]
    fn a_measure_used_without_aggregation_groups_the_marks() {
        let output = compile(&sheet_with(
            json!(["[ds].[none:Discount:ok]"]),
            json!({"encodings": {"text": ["[ds].[sum:Sales:qk]"]}}),
        ))
        .unwrap();
        let visual = &output["visuals"][0];
        assert_eq!(visual["data_roles"]["x_axis"], "field:Discount");
        let groups = visual["query"]["group_by"].as_array().unwrap();
        assert!(groups.contains(&expression("field_ref", "Discount", "")));
        assert!(sheet_notices(&output).is_empty());
    }

    #[test]
    fn a_member_filter_on_an_aggregated_value_keeps_its_notice() {
        let output = |pill: &str| {
            let mut input = sheet_with(json!(["[ds].[sum:Sales:qk]"]), json!({}));
            input["worksheets"][0]["filters"] = json!([0]);
            input["filters"][0]["name"] = json!(format!("[ds].[{pill}]"));
            input["filters"][0]["attributes"] =
                tagged(json!({"class": "categorical", "operator": "eq", "values": ["Keep"]}));
            compile(&input).unwrap()
        };
        let aggregated = output("usr:Keep:nk");
        assert_eq!(filter_notice(&aggregated), AGGREGATED_FILTER);
        assert_eq!(aggregated["visuals"][0]["query"]["filters"], json!([]));
        let plain = output("none:Region:nk");
        assert_eq!(filter_notice(&plain), "");
        assert_eq!(
            plain["visuals"][0]["query"]["filters"][0]["values"],
            json!([["string", "Keep"]])
        );
    }

    #[test]
    fn a_baseline_measure_joined_by_a_line_becomes_a_bar() {
        let mut input = request(
            json!({
                "rows": ["none:Region:nk"],
                "columns": ["Multiple Values"],
                "encodings": {"path": [":Measure Names"], "text": ["[ds].[sum:Sales:qk]"]},
                "datasources": ["ds"]
            }),
            json!({"type-v2": "worksheet"}),
            json!({"operator": "in", "values": ["[ds].[usr:Zero:qk]", "[ds].[sum:Sales:qk]"]}),
        );
        input["worksheets"][0]["mark"] = json!("Line");
        input["filters"][0]["name"] = json!("[ds].[:Measure Names]");
        input["model"]["metrics"] = json!([
            {"name": "Sales", "aggregation": "sum", "entity": "ds"},
            {"name": "Zero", "aggregation": "avg", "entity": "ds"},
        ]);
        input["calculations"] = json!([{
            "name": "[Zero]",
            "attributes": tagged(json!({"formula": "AVG(0)"})),
            "grouped": false,
            "classification": {"supported": true, "reason": ""},
        }]);
        let visual = compile(&input).unwrap()["visuals"][0].clone();
        assert_eq!(visual["kind"], "bar");
        assert_eq!(
            visual["data_roles"],
            json!({"y_axis": "field:Region", "label": "measure:Sales", "x_axis": "measure:Sales"})
        );
        input["calculations"][0]["attributes"] = tagged(json!({"formula": "AVG([Cost])"}));
        assert_eq!(compile(&input).unwrap()["visuals"][0]["kind"], "line");
    }

    #[test]
    fn a_control_starts_with_the_filter_saved_in_its_sheets() {
        let mut input = request(
            json!({"rows": ["[ds].[none:Region:nk]"], "columns": ["[ds].[sum:Sales:qk]"], "datasources": ["ds"]}),
            json!({"type-v2": "worksheet"}),
            json!({"operator": "eq", "values": ["East"]}),
        );
        input["dashboards"][0]["attributes"] = tagged(json!({"controls": [{"field": "Region"}]}));
        let condition =
            |input: &Value| compile(input).unwrap()["interaction_pages"][0]["filters"][0].clone();
        assert_eq!(condition(&input)["values"], json!([["string", "East"]]));
        input["worksheets"][0]["filters"] = json!([]);
        assert_eq!(condition(&input)["values"], json!([]));
    }

    #[test]
    fn pages_keep_their_size_texts_and_hidden_sheets() {
        let mut input = request(
            json!({"rows": ["[ds].[none:Region:nk]"], "datasources": ["ds"]}),
            json!({"x": 50000, "w": 50000, "h": 100000, "type-v2": "worksheet"}),
            json!({}),
        );
        input["dashboards"][0]["attributes"] =
            tagged(json!({"size": {"width": "1400", "height": "800"}}));
        let zones = input["dashboards"][0]["zones"].as_array_mut().unwrap();
        zones.push(json!({"name": "1", "attributes": tagged(json!({"type-v2": "text", "text_content": "How to read"}))}));
        zones.push(json!({"name": "2", "attributes": tagged(json!({"type-v2": "bitmap"}))}));
        zones.push(json!({"name": "3", "attributes": tagged(json!({"type-v2": "text", "text_content": "Next story point", "hidden": "true"}))}));
        let mut hidden = input["worksheets"][0].clone();
        hidden["name"] = json!("Tooltip");
        hidden["attributes"] = tagged(json!({"hidden_window": true}));
        input["worksheets"].as_array_mut().unwrap().push(hidden);
        let output = compile(&input).unwrap();
        let visuals = output["visuals"].as_array().unwrap();
        assert_eq!(visuals.len(), 3);
        assert!(visuals[1]["geometry"].get("visibility").is_none());
        assert_eq!(visuals[2]["geometry"]["visibility"], "hidden");
        assert_eq!(visuals[0]["geometry"]["x"], json!(700.0));
        assert_eq!(visuals[0]["geometry"]["height"], json!(800.0));
        assert_eq!(visuals[1]["kind"], "text_box");
        assert_eq!(visuals[1]["title"], "How to read");
        assert_eq!(output["capabilities"][1]["status"], "unsupported");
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
        assert_eq!(iso(739_000).unwrap(), "2024-04-24");
        let filters: Vec<Value> = visual["query"]["filters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|filter| json!([filter["op"], filter["values"]]))
            .collect();
        assert_eq!(
            json!(filters),
            json!([
                ["gte", [["string", "2024-03-01"]]],
                ["lt", [["string", "2024-05-01"]]],
            ])
        );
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
        assert_eq!(
            compiled(
                json!(["[ds].[sum:Foreign:qk]"]),
                json!({"Foreign": "n#,##0"})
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
            (json!(["[ds].[usr:Rows:qk]"]), json!({"Rows": "n#,##0"})),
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
    fn measures_with_different_formats_keep_their_own() {
        let compiled = |formats: Value| {
            let mut value = request(
                json!({"rows": ["[ds].[none:Region:nk]"], "columns": ["[ds].[sum:Sales:qk]", "[ds].[sum:Cost:qk]"], "datasources": ["ds"]}),
                json!({}),
                json!({}),
            );
            value["model"]["metrics"] = json!([
                {"name": "Sales", "aggregation": "sum", "entity": "ds"},
                {"name": "Cost", "aggregation": "sum", "entity": "ds"},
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
            compile(&value).unwrap()["visuals"][0]["role_formats"].clone()
        };
        assert_eq!(
            compiled(json!({"Sales": "c\"$\"#,##0", "Cost": "p0.0%"})),
            json!({"measure:Sales": "\"$\"#,##0", "measure:Cost": "0.0%"})
        );
        assert_eq!(
            compiled(json!({"Sales": null, "Cost": "p0.0%"})),
            json!({"measure:Cost": "0.0%"})
        );
        assert_eq!(compiled(json!({"Sales": null, "Cost": null})), Value::Null);
    }

    #[test]
    fn captions_travel_with_the_fields_that_have_one() {
        let mut value = request(
            json!({"rows": ["[ds].[none:Region:nk]"], "columns": ["[ds].[sum:Calculation_1:qk]"], "datasources": ["ds"]}),
            json!({}),
            json!({}),
        );
        value["model"]["metrics"] =
            json!([{"name": "Calculation_1", "aggregation": "sum", "entity": "ds"}]);
        value["datasources"][0]["fields"] = json!([
            {"name": "[Calculation_1]", "attributes": tagged(json!({"caption": "Profit Ratio"})), "unnamed": []},
            {"name": "[Region]", "attributes": tagged(json!({})), "unnamed": []},
        ]);
        assert_eq!(
            compile(&value).unwrap()["visuals"][0]["role_labels"],
            json!({"measure:Calculation_1": "Profit Ratio"})
        );
    }

    #[test]
    fn number_formats_set_on_a_sheet_win_over_the_field_default() {
        let compiled = |column: &str, formats: Value| {
            let mut value = request(
                json!({"rows": ["[ds].[none:Region:nk]"], "columns": [column], "datasources": ["ds"],
                    "formats": formats}),
                json!({}),
                json!({}),
            );
            value["model"]["metrics"] = json!([
                {"name": "Sales", "aggregation": "sum", "entity": "ds"},
            ]);
            value["datasources"][0]["fields"] = json!([{
                "name": "[Sales]",
                "attributes": tagged(json!({"default-format": "n#,##0.00"})),
                "unnamed": [],
            }]);
            compile(&value).unwrap()["visuals"][0]["format_string"].clone()
        };
        let sum = "[ds].[sum:Sales:qk]";
        let dollars = "c\"$\"#,##0;(\"$\"#,##0)";
        for (column, field, format, expected) in [
            (sum, sum, dollars, json!("\"$\"#,##0;(\"$\"#,##0)")),
            (sum, "[ds].[avg:Sales:qk]", dollars, json!("#,##0.00")),
            (sum, "[other].[sum:Sales:qk]", dollars, json!("#,##0.00")),
            (sum, sum, "*00000", Value::Null),
            (
                "[ds].[cnt:Sales:qk]",
                "[ds].[cnt:Sales:qk]",
                "n#,##0",
                json!("#,##0"),
            ),
        ] {
            assert_eq!(
                compiled(column, json!([{"field": field, "format": format}])),
                expected,
                "{column} {field} {format}"
            );
        }
    }

    #[test]
    fn a_text_measure_on_color_does_not_hide_the_number_format() {
        let compiled = |pill: &str| {
            let sum = "[ds].[sum:Sales:qk]";
            let mut value = request(
                json!({"rows": ["[ds].[none:Region:nk]"], "columns": [sum], "datasources": ["ds"],
                    "encodings": {"color": [pill]}, "formats": [{"field": sum, "format": "n#,##0"}]}),
                json!({}),
                json!({}),
            );
            value["model"]["metrics"] = json!([
                {"name": "Sales", "aggregation": "sum", "entity": "ds"},
                {"name": "Sign", "aggregation": "", "entity": "ds"},
            ]);
            compile(&value).unwrap()["visuals"][0]["format_string"].clone()
        };
        assert_eq!(compiled("[ds].[usr:Sign:nk]"), json!("#,##0"));
        assert_eq!(compiled("[ds].[usr:Sign:qk]"), Value::Null);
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
