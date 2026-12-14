use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use roxmltree::{Node, NodeId};
use serde_json::{Map, Value, json};

use crate::py::{
    Outcome, attr, attr_or, child_path, children, descendants, digit_value, int_from_float_text,
    int_text, itertext, lower, nonempty, quoted, strip, strip_brackets, text, title,
};

static QUALIFIED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[[^\]]*\]\.\[([^\]]+)\]").expect("static regex"));
static BRACKETED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]]+)\]").expect("static regex"));
static TITLE_BREAK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[ \t]*\n[ \t]*").expect("static regex"));

const PSEUDO_FIELDS: [&str; 3] = ["multiple values", "measure names", ":measure names"];
const AGGREGATIONS: [&str; 8] = ["sum", "avg", "min", "max", "cnt", "count", "median", "fval"];
const ENCODING_ROLES: [&str; 10] = [
    "color", "detail", "geometry", "label", "lod", "path", "shape", "size", "text", "tooltip",
];
const TOOLTIP_PREFIXES: [&str; 4] = ["tooltip", "Tooltip", "__", "TOOLTIP"];

pub type DatasourceMap = HashMap<String, String>;

pub struct Zone {
    worksheet_name: String,
    order: usize,
    bounds: Option<[i64; 4]>,
    z_order: i64,
    floating: bool,
    show_title: bool,
}

impl Zone {
    pub fn layout(&self) -> Option<Value> {
        self.bounds.map(|[x, y, width, height]| {
            json!({"x": x, "y": y, "width": width, "height": height, "z_order": self.z_order})
        })
    }

    pub fn to_layout_dict(&self) -> Value {
        let bound = |index: usize| self.bounds.map(|values| values[index]);
        json!({
            "worksheet_name": self.worksheet_name,
            "order": self.order,
            "x": bound(0),
            "y": bound(1),
            "width": bound(2),
            "height": bound(3),
            "z_order": self.z_order,
            "floating": self.floating,
            "show_title": self.show_title,
        })
    }
}

fn zone_bounds(zone: Node) -> Outcome<Option<[i64; 4]>> {
    let mut values = [0i64; 4];
    for (slot, key) in values.iter_mut().zip(["x", "y", "w", "h"]) {
        match int_from_float_text(attr_or(zone, key, ""))? {
            Some(value) => *slot = value,
            None => return Ok(None),
        }
    }
    if values[2] <= 0 || values[3] <= 0 {
        return Ok(None);
    }
    Ok(Some(values))
}

pub fn extract_zone(zone: Node, worksheet_name: &str, order: usize) -> Outcome<Zone> {
    let bounds = zone_bounds(zone)?;
    let order_value = i64::try_from(order).map_err(|_| "integer_overflow")?;
    let z_order = match attr(zone, "z-order").or_else(|| attr(zone, "z")) {
        Some(raw) => int_text(raw)?.unwrap_or(order_value),
        None => order_value,
    };
    Ok(Zone {
        worksheet_name: worksheet_name.to_owned(),
        order,
        bounds,
        z_order,
        floating: lower(attr_or(zone, "floating", "false")) == "true",
        show_title: lower(attr_or(zone, "show-title", "true")) != "false",
    })
}

pub fn join_title_runs(runs: &[Node]) -> String {
    let joined: String = runs.iter().map(|run| text(*run).unwrap_or("")).collect();
    let replaced = strip(&joined).replace('\u{c6}', "\n");
    let collapsed = TITLE_BREAK.replace_all(&replaced, "\n");
    strip(&collapsed).to_owned()
}

fn root_list<'a, 'i>(node: Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
    vec![node]
}

fn element_children<'a, 'i>(nodes: &[Node<'a, 'i>]) -> Vec<Node<'a, 'i>> {
    nodes
        .iter()
        .flat_map(|node| node.children().filter(Node::is_element))
        .collect()
}

fn with_attr<'a, 'i>(nodes: Vec<Node<'a, 'i>>, name: &str, value: &str) -> Vec<Node<'a, 'i>> {
    nodes
        .into_iter()
        .filter(|node| attr(*node, name) == Some(value))
        .collect()
}

pub fn normalize_field(raw: &str) -> String {
    let mut candidate = BRACKETED
        .captures_iter(raw)
        .last()
        .and_then(|captures| captures.get(1))
        .map_or(raw, |found| found.as_str());
    if candidate.contains(':') {
        let parts: Vec<&str> = candidate.split(':').collect();
        if parts.len() > 1 && !parts[1].is_empty() {
            candidate = parts[1];
        }
    }
    strip(&candidate.replace(['[', ']'], "")).to_owned()
}

pub fn datasources(root: Node) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for datasource in descendants(root, "datasource") {
        let Some(name) = attr(datasource, "caption").or_else(|| attr(datasource, "name")) else {
            continue;
        };
        if name.is_empty() || name.contains("Parameters") {
            continue;
        }
        let clean = strip(&name.replace(['[', ']', '.'], "")).to_owned();
        if !names.contains(&clean) {
            names.push(clean);
        }
    }
    names
}

pub fn detailed_datasources(root: Node) -> Vec<Value> {
    let mut connections = Vec::new();
    for datasource in descendants(root, "datasource") {
        let Some(ds_name) =
            nonempty(attr(datasource, "caption")).or_else(|| nonempty(attr(datasource, "name")))
        else {
            continue;
        };
        if ds_name.contains("Parameters") {
            continue;
        }
        let mut kind = "Unknown";
        let mut table: Option<String> = None;
        let mut query = "";
        let mut server = "";
        let mut database = "";
        let mut schema = "";
        let mut schema_owned: Option<String> = None;
        if let Some(conn) = descendants(datasource, "connection").into_iter().next() {
            server = nonempty(attr(conn, "server"))
                .or_else(|| nonempty(attr(conn, "host")))
                .unwrap_or("");
            database = nonempty(attr(conn, "dbname"))
                .or_else(|| nonempty(attr(conn, "database")))
                .unwrap_or("");
            schema = nonempty(attr(conn, "schema")).unwrap_or("");
            let relations = descendants(conn, "relation");
            let relation = relations
                .iter()
                .find(|item| {
                    matches!(attr(**item, "type"), Some("table" | "text"))
                        && !attr_or(**item, "table", "").contains("[Extract].")
                })
                .or_else(|| relations.first());
            if let Some(relation) = relation {
                kind = nonempty(attr(*relation, "type")).unwrap_or("Unknown");
                if kind == "text" {
                    table = Some("CUSTOM SQL".to_owned());
                    query = text(*relation).map_or("", strip);
                } else if let Some(raw) =
                    nonempty(attr(*relation, "table")).or_else(|| nonempty(attr(*relation, "name")))
                {
                    let clean = raw.replace(['[', ']'], "").trim_end_matches('$').to_owned();
                    if let Some((first, _)) = clean.split_once('.') {
                        schema_owned = Some(first.to_owned());
                    }
                    table = Some(clean);
                }
            }
        }
        if table.as_deref().is_none_or(str::is_empty)
            && ds_name.contains('_')
            && !ds_name.contains(' ')
        {
            table = Some(ds_name.to_owned());
        }
        connections.push(datasource_json(
            ds_name,
            datasource,
            kind,
            table.as_deref(),
            query,
            [server, database, schema_owned.as_deref().unwrap_or(schema)],
        ));
    }
    connections
}

fn datasource_json(
    ds_name: &str,
    datasource: Node,
    kind: &str,
    table: Option<&str>,
    query: &str,
    [server, database, schema]: [&str; 3],
) -> Value {
    json!({
        "Fuente_Datos_Tableau": ds_name,
        "DataSource_Name_Internal": attr_or(datasource, "name", ""),
        "Tipo": kind,
        "Nombre_Tabla_Redshift": table,
        "Query_SQL_Completa": query,
        "Server": server,
        "Database": database,
        "Schema": schema,
    })
}

pub fn dashboards_structure(root: Node) -> Vec<Value> {
    let names: HashSet<Option<&str>> = descendants(root, "worksheet")
        .into_iter()
        .map(|sheet| attr(sheet, "name"))
        .collect();
    descendants(root, "dashboard")
        .into_iter()
        .map(|dashboard| {
            let mut sheets: Vec<Option<&str>> = Vec::new();
            for zone in descendants(dashboard, "zone") {
                let zone_name = attr(zone, "name");
                if names.contains(&zone_name) && !sheets.contains(&zone_name) {
                    sheets.push(zone_name);
                }
            }
            json!({"name": attr(dashboard, "name"), "sheets": sheets})
        })
        .collect()
}

fn is_worksheet_zone(zone: Node) -> bool {
    if matches!(
        attr(zone, "type-v2"),
        Some("filter" | "paramctrl" | "legend" | "title")
    ) {
        return false;
    }
    matches!(attr(zone, "type"), None | Some("worksheet"))
}

fn dashboard_objects(zones_root: Node) -> Outcome<Vec<Value>> {
    let mut objects = Vec::new();
    for zone in descendants(zones_root, "zone") {
        let kind = nonempty(attr(zone, "type-v2")).or_else(|| attr(zone, "type"));
        if kind != Some("web") {
            continue;
        }
        let layout = extract_zone(zone, "Dashboard web object", objects.len())?.layout();
        let url = strip(attr_or(zone, "param", ""));
        let Some(layout) = layout else { continue };
        if url.is_empty() {
            continue;
        }
        objects.push(json!({"Tipo": "web", "Url": url, "Layout": layout}));
    }
    Ok(objects)
}

struct ControlSources<'a, 'i> {
    worksheets: HashMap<&'a str, Node<'a, 'i>>,
    shared_members: HashMap<&'a str, &'a str>,
    parameters: HashMap<&'a str, Node<'a, 'i>>,
}

impl<'a, 'i> ControlSources<'a, 'i> {
    fn new(root: Node<'a, 'i>, worksheets: &[Node<'a, 'i>]) -> Self {
        let mut sources = Self {
            worksheets: HashMap::with_capacity(worksheets.len()),
            shared_members: HashMap::new(),
            parameters: HashMap::new(),
        };
        for &sheet in worksheets {
            if let Some(name) = attr(sheet, "name") {
                sources.worksheets.entry(name).or_insert(sheet);
            }
        }
        for filter in child_path(descendants(root, "shared-view"), &["filter"]) {
            if let Some(column) = attr(filter, "column")
                && let Some(group) = children(filter, "groupfilter").first()
            {
                sources
                    .shared_members
                    .entry(column)
                    .or_insert(attr_or(*group, "member", ""));
            }
        }
        let datasources = with_attr(descendants(root, "datasource"), "name", "Parameters");
        for column in child_path(datasources, &["column"]) {
            if let Some(name) = attr(column, "name") {
                sources.parameters.entry(name).or_insert(column);
            }
        }
        sources
    }
}

fn filter_control(
    sources: &ControlSources<'_, '_>,
    zone: Node,
    param: &str,
    layout: Value,
) -> Outcome<Option<Value>> {
    let datasource_name = param
        .split("].[")
        .next()
        .unwrap_or("")
        .trim_start_matches('[');
    let instance = strip_brackets(param.rsplit(".[").next().unwrap_or(""));
    let parts: Vec<&str> = instance.split(':').collect();
    if parts.len() < 3 {
        return Ok(None);
    }
    let base_field = parts[parts.len() - 2];
    let zone_name = quoted(attr_or(zone, "name", ""))?;
    let mut label = title(&base_field.replace('_', " "))?;
    if let Some(&worksheet) = sources.worksheets.get(zone_name) {
        let field = quoted(param)?;
        let rules = with_attr(
            descendants(worksheet, "style-rule"),
            "element",
            "quick-filter",
        );
        let format = with_attr(child_path(rules, &["format"]), "field", field);
        if let Some(format) = format.first() {
            let value = attr(*format, "value").map_or(label, str::to_owned);
            label = value.trim_end_matches(':').to_owned();
        }
    }
    if lower(parts[0]) == "yr" {
        let column = quoted(param)?;
        let default = sources.shared_members.get(column).copied().unwrap_or("");
        let value = match digit_value(default)? {
            Some(number) => json!(number),
            None => json!(default),
        };
        let title_text = if label.is_empty() {
            "Select Year".to_owned()
        } else {
            label
        };
        return Ok(Some(json!({
            "Tipo": "year_filter",
            "Fuente_Datos": datasource_name,
            "Campo_Base": base_field,
            "Campo": format!("{base_field} Year"),
            "Valor": value,
            "Titulo": title_text,
            "Layout": layout,
        })));
    }
    Ok(Some(json!({
        "Tipo": "categorical_filter",
        "Fuente_Datos": datasource_name,
        "Campo": base_field,
        "Valor": "",
        "Titulo": label,
        "Layout": layout,
    })))
}

fn parameter_control(
    sources: &ControlSources<'_, '_>,
    zone: Node,
    param: &str,
    layout: Value,
) -> Outcome<Option<Value>> {
    let parameter_name = quoted(strip_brackets(param.rsplit(".[").next().unwrap_or("")))?;
    let target = format!("[{parameter_name}]");
    let Some(&parameter) = sources.parameters.get(target.as_str()) else {
        return Ok(None);
    };
    let options: Vec<Value> = child_path(root_list(parameter), &["aliases", "alias"])
        .into_iter()
        .map(|alias| json!({"value": attr_or(alias, "key", ""), "label": attr_or(alias, "value", "")}))
        .collect();
    let runs = child_path(root_list(zone), &["formatted-text", "run"]);
    let title_text = match runs.first() {
        Some(run) => itertext(*run),
        None => attr_or(parameter, "caption", parameter_name).to_owned(),
    };
    Ok(Some(json!({
        "Tipo": "parameter",
        "Parametro": parameter_name,
        "Valor": attr_or(parameter, "value", ""),
        "Opciones": options,
        "Titulo": title_text,
        "Layout": layout,
    })))
}

fn dashboard_controls(sources: &ControlSources<'_, '_>, zones_root: Node) -> Outcome<Vec<Value>> {
    let mut controls = Vec::new();
    for zone in descendants(zones_root, "zone") {
        let kind = attr(zone, "type-v2");
        if !matches!(kind, Some("filter" | "paramctrl")) {
            continue;
        }
        let param = attr_or(zone, "param", "");
        let layout = extract_zone(zone, attr_or(zone, "name", ""), controls.len())?.layout();
        let Some(layout) = layout else { continue };
        if param.is_empty() {
            continue;
        }
        let control = if kind == Some("filter") {
            if !param.contains(':') {
                continue;
            }
            filter_control(sources, zone, param, layout)?
        } else {
            parameter_control(sources, zone, param, layout)?
        };
        controls.extend(control);
    }
    Ok(controls)
}

pub fn dashboard_title(dashboard: Node, zones_root: Node) -> Outcome<Option<Value>> {
    let runs = child_path(
        root_list(dashboard),
        &["layout-options", "title", "formatted-text", "run"],
    );
    let dashboard_name = attr_or(dashboard, "name", "");
    let mut text_value = join_title_runs(&runs).replace("<Sheet Name>", dashboard_name);
    let zones = descendants(zones_root, "zone");
    let zone = zones
        .iter()
        .find(|zone| attr(**zone, "type-v2") == Some("title"))
        .or_else(|| {
            zones
                .iter()
                .find(|zone| attr(**zone, "type") == Some("title"))
        });
    let Some(zone) = zone else { return Ok(None) };
    if text_value.is_empty() {
        dashboard_name.clone_into(&mut text_value);
    }
    if text_value.is_empty() {
        return Ok(None);
    }
    let layout = extract_zone(*zone, "Dashboard title", 0)?.layout();
    Ok(layout.map(|layout| json!({"Texto": text_value, "Layout": layout})))
}

struct Dashboard {
    name: String,
    zones: Vec<Zone>,
    controls: Vec<Value>,
    objects: Vec<Value>,
    title: Option<Value>,
}

pub fn workbook_ir(root: Node, typed: bool) -> Outcome<Value> {
    let worksheets = descendants(root, "worksheet");
    let control_sources = ControlSources::new(root, &worksheets);
    let mut dashboard_order: HashMap<&str, usize> = HashMap::new();
    for (index, window) in child_path(descendants(root, "windows"), &["window"])
        .into_iter()
        .enumerate()
    {
        if attr(window, "class") == Some("dashboard")
            && let Some(name) = nonempty(attr(window, "name"))
        {
            dashboard_order.insert(name, index);
        }
    }
    let mut used: HashSet<&str> = HashSet::new();
    let mut dashboards: Vec<Dashboard> = Vec::new();
    for dashboard in descendants(root, "dashboard") {
        let Some(zones_root) = children(dashboard, "zones").into_iter().next() else {
            continue;
        };
        let mut zones = Vec::new();
        for zone in descendants(zones_root, "zone") {
            let Some(name) = attr(zone, "name") else {
                continue;
            };
            if !control_sources.worksheets.contains_key(name) || !is_worksheet_zone(zone) {
                continue;
            }
            zones.push(extract_zone(zone, name, zones.len())?);
            used.insert(name);
        }
        let controls = dashboard_controls(&control_sources, zones_root)?;
        let title_value = dashboard_title(dashboard, zones_root)?;
        let objects = dashboard_objects(zones_root)?;
        dashboards.push(Dashboard {
            name: nonempty(attr(dashboard, "name"))
                .unwrap_or("Dashboard Sin Nombre")
                .to_owned(),
            zones,
            controls,
            objects,
            title: title_value,
        });
    }
    let fallback = dashboard_order.len();
    dashboards.sort_by_key(|dashboard| {
        dashboard_order
            .get(dashboard.name.as_str())
            .copied()
            .unwrap_or(fallback)
    });
    let mut standalone: Vec<&str> = Vec::new();
    for sheet in &worksheets {
        let Some(name) = nonempty(attr(*sheet, "name")) else {
            continue;
        };
        if used.contains(name) || attr(*sheet, "hidden") == Some("true") {
            continue;
        }
        if TOOLTIP_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            continue;
        }
        standalone.push(name);
    }
    let mut details = Map::new();
    if typed {
        let mut mapa = DatasourceMap::new();
        for datasource in descendants(root, "datasource") {
            if let Some(internal) = nonempty(attr(datasource, "name")) {
                let caption = nonempty(attr(datasource, "caption")).unwrap_or(internal);
                mapa.insert(internal.to_owned(), caption.to_owned());
            }
        }
        for sheet in &worksheets {
            let Some(name) = nonempty(attr(*sheet, "name")) else {
                continue;
            };
            if let Some(info) = worksheet_info(*sheet, &mapa, Some(root))? {
                details.insert(name.to_owned(), info);
            }
        }
        standalone.retain(|name| details.contains_key(*name));
    }
    let dashboards_json: Vec<Value> = dashboards
        .into_iter()
        .map(|dashboard| {
            json!({
                "name": dashboard.name,
                "zones": dashboard.zones.iter().map(Zone::to_layout_dict).collect::<Vec<_>>(),
                "controls": dashboard.controls,
                "objects": dashboard.objects,
                "title": dashboard.title,
            })
        })
        .collect();
    Ok(json!({
        "dashboards": dashboards_json,
        "standalone": standalone,
        "worksheet_details": details,
    }))
}

struct Shelf<'s> {
    ds_names_lower: &'s HashSet<String>,
    field_meta: &'s HashMap<String, (String, String)>,
}

impl Shelf<'_> {
    fn meta(&self, field: &str) -> (&str, &str) {
        self.field_meta
            .get(field)
            .map_or(("", ""), |(role, datatype)| {
                (role.as_str(), datatype.as_str())
            })
    }

    fn refs(&self, raw: Option<&str>) -> Vec<(String, bool)> {
        let Some(raw) = nonempty(raw) else {
            return Vec::new();
        };
        let mut tokens: Vec<&str> = QUALIFIED
            .captures_iter(raw)
            .filter_map(|captures| captures.get(1).map(|found| found.as_str()))
            .collect();
        if tokens.is_empty() {
            tokens = BRACKETED
                .captures_iter(raw)
                .filter_map(|captures| captures.get(1).map(|found| found.as_str()))
                .collect();
        }
        let mut refs: Vec<(String, bool)> = Vec::new();
        for token in tokens {
            let parts: Vec<&str> = token.split(':').collect();
            let prefix = if parts.len() > 1 {
                lower(parts[0])
            } else {
                String::new()
            };
            let field = if parts.len() > 2 && !parts[parts.len() - 2].is_empty() {
                parts[parts.len() - 2]
            } else {
                token
            };
            let field_lower = lower(field);
            if PSEUDO_FIELDS.contains(&field_lower.as_str())
                || self.ds_names_lower.contains(&field_lower)
            {
                continue;
            }
            let (role, datatype) = self.meta(field);
            let derivations: HashSet<String> = parts[..parts.len().saturating_sub(2)]
                .iter()
                .map(|part| lower(part))
                .collect();
            let mut is_measure = role == "measure"
                || AGGREGATIONS
                    .iter()
                    .any(|aggregation| derivations.contains(*aggregation));
            if prefix == "usr" && datatype == "string" {
                is_measure = false;
            }
            let projected = if !is_measure && derivations.contains("mn") {
                format!("{field} Month")
            } else if !is_measure && derivations.contains("yr") {
                format!("{field} Year")
            } else {
                field.to_owned()
            };
            let entry = (projected, is_measure);
            if !refs.contains(&entry) {
                refs.push(entry);
            }
        }
        let monthly_bases: HashSet<String> = refs
            .iter()
            .filter(|(_, is_measure)| !is_measure)
            .filter_map(|(name, _)| name.strip_suffix(" Month").map(str::to_owned))
            .collect();
        refs.into_iter()
            .filter(|(name, is_measure)| {
                *is_measure
                    || name
                        .strip_suffix(" Year")
                        .is_none_or(|base| !monthly_bases.contains(base))
            })
            .collect()
    }
}

fn push_unique(target: &mut Vec<String>, value: &str) {
    if !target.iter().any(|item| item == value) {
        target.push(value.to_owned());
    }
}

fn add_alias_labels(column: Node, labels: &mut Map<String, Value>) {
    for alias in child_path(root_list(column), &["aliases", "alias"]) {
        let field = normalize_field(attr_or(alias, "key", ""));
        if let Some(value) = nonempty(attr(alias, "value"))
            && !field.is_empty()
        {
            labels.insert(field, Value::String(value.to_owned()));
        }
    }
}

fn last_with_text<'a, 'i>(worksheet: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    descendants(worksheet, name)
        .into_iter()
        .rev()
        .find(|node| text(*node).is_some_and(|value| !strip(value).is_empty()))
}

fn resolve_mark_type(worksheet: Node) -> Outcome<String> {
    let mut mark_type = "unknown".to_owned();
    if let Some(graph) = child_path(descendants(worksheet, "style"), &["graph"]).first() {
        mark_type = attr(*graph, "type")
            .ok_or("python_attribute_error")?
            .to_owned();
    }
    if mark_type == "unknown" {
        let rules = with_attr(
            child_path(descendants(worksheet, "style"), &["style-rule"]),
            "element",
            "mark",
        );
        let formats = with_attr(child_path(rules, &["format"]), "attr", "mark-type");
        if let Some(format) = formats.first() {
            mark_type = attr_or(*format, "value", "unknown").to_owned();
        }
    }
    if mark_type == "unknown" || mark_type == "automatic" {
        let pane_marks = child_path(descendants(worksheet, "panes"), &["pane", "mark"]);
        if !pane_marks.is_empty() {
            let pane_types: Vec<String> = pane_marks
                .iter()
                .filter_map(|mark| nonempty(attr(*mark, "class")))
                .map(lower)
                .collect();
            let value = if pane_types.iter().any(|kind| kind == "area") {
                "area"
            } else {
                pane_types.first().ok_or("python_index_error")?.as_str()
            };
            if !value.is_empty() {
                mark_type = lower(value);
            }
        }
    }
    Ok(mark_type)
}

struct Shelves {
    rows: Vec<String>,
    columns: Vec<String>,
    measures: Vec<String>,
    row_measures: Vec<String>,
    column_measures: Vec<String>,
}

fn add_shelf(
    refs: Vec<(String, bool)>,
    measures: &mut Vec<String>,
    dimensions: &mut Vec<String>,
    shelf_measures: &mut Vec<String>,
) {
    for (field, is_measure) in refs {
        if is_measure {
            push_unique(measures, &field);
            push_unique(shelf_measures, &field);
        } else {
            push_unique(dimensions, &field);
        }
    }
}

fn measure_value_instances(worksheet: Node, shelf: &Shelf, measures: &mut Vec<String>) {
    let instances = descendants(worksheet, "column-instance");
    let mut ordered_fields: Vec<String> = Vec::new();
    for manual_sort in descendants(worksheet, "manual-sort") {
        if !lower(attr_or(manual_sort, "column", "")).contains("measure names") {
            continue;
        }
        for bucket in child_path(root_list(manual_sort), &["dictionary", "bucket"]) {
            let field = normalize_field(text(bucket).unwrap_or(""));
            if !field.is_empty() && !ordered_fields.contains(&field) {
                ordered_fields.push(field);
            }
        }
    }
    let mut by_field: HashMap<&str, Node> = HashMap::new();
    for instance in &instances {
        by_field.insert(strip_brackets(attr_or(*instance, "column", "")), *instance);
    }
    let mut ordered: Vec<Node> = ordered_fields
        .iter()
        .filter_map(|field| by_field.get(field.as_str()).copied())
        .collect();
    let seen: HashSet<NodeId> = ordered.iter().map(Node::id).collect();
    ordered.extend(instances.iter().filter(|item| !seen.contains(&item.id())));
    for instance in ordered {
        let column_name = strip_brackets(attr_or(instance, "column", ""));
        let derivation = lower(attr_or(instance, "derivation", ""));
        let (role, datatype) = shelf.meta(column_name);
        let quantitative = role == "measure" || matches!(datatype, "real" | "integer" | "decimal");
        if !column_name.is_empty() && !derivation.is_empty() && derivation != "none" && quantitative
        {
            push_unique(measures, column_name);
        }
    }
}

pub fn worksheet_info(
    worksheet: Node,
    mapa: &DatasourceMap,
    workbook_root: Option<Node>,
) -> Outcome<Option<Value>> {
    let nombre = nonempty(attr(worksheet, "name"))
        .or_else(|| nonempty(attr(worksheet, "caption")))
        .unwrap_or("Sin nombre");
    if descendants(worksheet, "mark").is_empty()
        && descendants(worksheet, "visualization").is_empty()
    {
        return Ok(None);
    }
    let mark_type = resolve_mark_type(worksheet)?;
    let dependencies = descendants(worksheet, "datasource-dependencies");
    let datasource_internal = dependencies
        .first()
        .map_or("", |dep| attr_or(*dep, "datasource", ""));
    let datasource_name = if dependencies.is_empty() {
        "Desconocido"
    } else {
        mapa.get(datasource_internal)
            .map_or(datasource_internal, String::as_str)
    };
    let ds_names_lower: HashSet<String> = mapa.values().map(|value| lower(value)).collect();
    let mut field_meta: HashMap<String, (String, String)> = HashMap::new();
    let mut field_labels = Map::new();
    for dependency in &dependencies {
        for column in descendants(*dependency, "column") {
            let c_name = attr_or(column, "name", "");
            if c_name.is_empty() {
                continue;
            }
            let clean = c_name.replace(['[', ']'], "");
            let clean_lower = lower(&clean);
            if ds_names_lower.contains(&clean_lower) {
                continue;
            }
            field_meta.insert(
                clean.clone(),
                (
                    attr_or(column, "role", "").to_owned(),
                    attr_or(column, "datatype", "").to_owned(),
                ),
            );
            if let Some(caption) = nonempty(attr(column, "caption")) {
                field_labels.insert(clean.clone(), Value::String(caption.to_owned()));
            }
            if clean_lower.trim_matches(':') == "measure names" {
                add_alias_labels(column, &mut field_labels);
            }
        }
    }
    if let Some(root) = workbook_root {
        let internal = quoted(datasource_internal)?;
        for datasource in with_attr(descendants(root, "datasource"), "name", internal) {
            for column in children(datasource, "column") {
                if lower(strip_brackets(attr_or(column, "name", ""))).trim_matches(':')
                    != "measure names"
                {
                    continue;
                }
                add_alias_labels(column, &mut field_labels);
            }
        }
    }
    let shelf = Shelf {
        ds_names_lower: &ds_names_lower,
        field_meta: &field_meta,
    };
    let rows_text = last_with_text(worksheet, "rows").and_then(text);
    let cols_text = last_with_text(worksheet, "cols").and_then(text);
    let mut shelves = Shelves {
        rows: Vec::new(),
        columns: Vec::new(),
        measures: Vec::new(),
        row_measures: Vec::new(),
        column_measures: Vec::new(),
    };
    if rows_text.is_some() {
        add_shelf(
            shelf.refs(rows_text),
            &mut shelves.measures,
            &mut shelves.rows,
            &mut shelves.row_measures,
        );
    }
    if cols_text.is_some() {
        add_shelf(
            shelf.refs(cols_text),
            &mut shelves.measures,
            &mut shelves.columns,
            &mut shelves.column_measures,
        );
    }
    let mut panel_measures: Vec<String> = Vec::new();
    for pane in child_path(descendants(worksheet, "panes"), &["pane"]) {
        let Some(axis) = attr(pane, "x-axis-name") else {
            continue;
        };
        for (field, is_measure) in shelf.refs(Some(axis)) {
            if is_measure {
                push_unique(&mut panel_measures, &field);
            }
        }
    }
    let mut sort_contract = Map::new();
    let shelf_sort = descendants(worksheet, "shelf-sort")
        .into_iter()
        .find(|node| attr(*node, "measure-to-sort-by").is_some());
    if let Some(shelf_sort) = shelf_sort {
        let refs = shelf.refs(attr(shelf_sort, "measure-to-sort-by"));
        if let Some((field, _)) = refs.first() {
            let direction = attr_or(shelf_sort, "direction", "ASC").to_uppercase();
            sort_contract.insert("Campo".to_owned(), Value::String(field.clone()));
            let label = if direction == "DESC" {
                "Descending"
            } else {
                "Ascending"
            };
            sort_contract.insert("Direccion".to_owned(), Value::String(label.to_owned()));
        }
    }
    let encodings = element_children(&descendants(worksheet, "encodings"));
    for encoding in &encodings {
        let raw = nonempty(attr(*encoding, "column")).or_else(|| attr(*encoding, "columns"));
        for (field, is_measure) in shelf.refs(raw) {
            if is_measure {
                push_unique(&mut shelves.measures, &field);
            }
        }
    }
    let shelf_text_parts: Vec<&str> = [rows_text.unwrap_or(""), cols_text.unwrap_or("")]
        .into_iter()
        .chain(encodings.iter().map(|item| attr_or(*item, "column", "")))
        .collect();
    let shelf_text = lower(&shelf_text_parts.join(" "));
    let uses_measure_values =
        shelf_text.contains("measure names") || shelf_text.contains("multiple values");
    if uses_measure_values {
        measure_value_instances(worksheet, &shelf, &mut shelves.measures);
    }
    let mut mark_norm = lower(&mark_type);
    let has_text_encoding = encodings
        .iter()
        .any(|item| lower(item.tag_name().name()) == "text");
    let has_dimension = !(shelves.rows.is_empty() && shelves.columns.is_empty());
    let has_measures = !shelves.measures.is_empty();
    let automatic = matches!(mark_norm.as_str(), "automatic" | "auto");
    let measure_values_text_table =
        uses_measure_values && (automatic || mark_norm == "text") && has_text_encoding;
    if measure_values_text_table
        || (automatic && has_text_encoding && has_dimension && has_measures)
    {
        mark_norm = "text".to_owned();
    } else if mark_norm == "unknown" {
        mark_norm = if has_dimension && has_measures {
            "bar"
        } else {
            "text"
        }
        .to_owned();
    }
    let title_text = worksheet_title(worksheet)?;
    if !has_dimension && !has_measures && !title_text.is_empty() {
        mark_norm = "textbox".to_owned();
    }
    Ok(Some(json!({
        "Nombre_Hoja": nombre,
        "Tipo_Marca": mark_type,
        "Tipo_Visual": mark_norm,
        "Fuente_Datos": datasource_name,
        "Campos_Filas": shelves.rows,
        "Campos_Columnas": shelves.columns,
        "Campos_Medidas": shelves.measures,
        "Campos_Medidas_Filas": shelves.row_measures,
        "Campos_Medidas_Columnas": shelves.column_measures,
        "Paneles_Medidas": panel_measures,
        "Orden": sort_contract,
        "Etiquetas_Campos": field_labels,
        "Encodings": mark_encodings(&encodings),
        "Filtros": worksheet_filters(worksheet),
        "Texto_Titulo": title_text,
    })))
}

fn single_members<'a>(filter: Node<'a, '_>) -> Vec<&'a str> {
    descendants(filter, "groupfilter")
        .into_iter()
        .filter(|member| {
            nonempty(attr(*member, "member")).is_some()
                && children(*member, "groupfilter").is_empty()
        })
        .map(|member| attr_or(member, "member", "").trim_matches('"'))
        .collect()
}

pub fn worksheet_title(worksheet: Node) -> Outcome<String> {
    let runs = child_path(
        root_list(worksheet),
        &["layout-options", "title", "formatted-text", "run"],
    );
    let mut text_value = join_title_runs(&runs);
    if text_value.is_empty() {
        return Ok(text_value);
    }
    text_value = text_value.replace("<Sheet Name>", attr_or(worksheet, "name", ""));
    for dependency in child_path(
        descendants(worksheet, "datasource-dependencies"),
        &["column"],
    ) {
        let name = strip_brackets(attr_or(dependency, "name", ""));
        if name.is_empty() || attr(dependency, "param-domain-type").is_none() {
            continue;
        }
        let value = quoted(attr_or(dependency, "value", ""))?;
        let alias = with_attr(
            child_path(root_list(dependency), &["aliases", "alias"]),
            "key",
            value,
        );
        let replacement = alias
            .first()
            .map_or(value, |item| attr_or(*item, "value", value));
        for pattern in [
            format!("<[Parameters].[{name}]>"),
            format!("<[{name}]>"),
            format!("[Parameters].[{name}]"),
            format!("[{name}]"),
        ] {
            text_value = text_value.replace(&pattern, replacement);
        }
    }
    for filter in descendants(worksheet, "filter") {
        let raw_column = attr_or(filter, "column", "");
        let members = single_members(filter);
        if !raw_column.is_empty() && members.len() == 1 {
            text_value = text_value.replace(&format!("<{raw_column}>"), members[0]);
        }
    }
    Ok(text_value)
}

fn mark_encodings(encodings: &[Node]) -> Map<String, Value> {
    let mut roles: Vec<(String, Vec<String>)> = Vec::new();
    for encoding in encodings {
        let role = lower(encoding.tag_name().name());
        let raw = nonempty(attr(*encoding, "column")).or_else(|| attr(*encoding, "columns"));
        let Some(raw) = nonempty(raw) else { continue };
        if !ENCODING_ROLES.contains(&role.as_str()) {
            continue;
        }
        let field = normalize_field(raw);
        if field.is_empty() {
            continue;
        }
        let position = match roles.iter().position(|(name, _)| *name == role) {
            Some(position) => position,
            None => {
                roles.push((role, Vec::new()));
                roles.len() - 1
            }
        };
        push_unique(&mut roles[position].1, &field);
    }
    roles
        .into_iter()
        .map(|(role, fields)| (role, json!(fields)))
        .collect()
}

fn worksheet_filters(worksheet: Node) -> Vec<Value> {
    let mut filters = Vec::new();
    for filter in descendants(worksheet, "filter") {
        let raw_field = attr_or(filter, "column", "");
        if raw_field.is_empty() {
            continue;
        }
        let field = normalize_field(raw_field);
        let values: Vec<&str> = descendants(filter, "groupfilter")
            .into_iter()
            .filter_map(|member| nonempty(attr(member, "member")))
            .map(|member| member.trim_matches('"'))
            .collect();
        let range = descendants(filter, "range").into_iter().next();
        let function = children(filter, "groupfilter")
            .first()
            .map_or("", |group| attr_or(*group, "function", ""));
        let operator = if function == "except" {
            "exclude"
        } else {
            "include"
        };
        let field_lower = lower(&field);
        let kind = if field_lower.contains("date") || field_lower.contains("fecha") {
            "date"
        } else if range.is_some() {
            "range"
        } else {
            "categorical"
        };
        filters.push(json!({
            "field": field,
            "kind": kind,
            "values": values,
            "operator": operator,
            "minimum": range.map_or("", |item| attr_or(item, "from", "")),
            "maximum": range.map_or("", |item| attr_or(item, "to", "")),
            "context": lower(attr_or(filter, "context", "false")) == "true",
            "tableau_class": attr_or(filter, "class", ""),
        }));
    }
    filters
}
