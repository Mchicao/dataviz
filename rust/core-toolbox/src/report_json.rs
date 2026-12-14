use crate::args::{Failure, Outcome, exact_keys, hex_bytes, raise, text};
use crate::py;
use crate::visual_mapper::map_visual_type;
use crate::xml::{attr, descendants, has_child_elements, leading_text, parse};
use roxmltree::Node;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

struct Ids {
    seed: Vec<u8>,
    counter: u64,
}

impl Ids {
    fn next(&mut self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(&self.seed);
        hasher.update(self.counter.to_be_bytes());
        self.counter += 1;
        let digest = hasher.finalize();
        let mut raw = [0u8; 10];
        raw.copy_from_slice(&digest[..10]);
        raw[6] = (raw[6] & 0x0f) | 0x40;
        raw[8] = (raw[8] & 0x3f) | 0x80;
        raw.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

struct Fields {
    rows: Vec<String>,
    cols: Vec<String>,
    measures: Vec<String>,
    table_name: String,
}

fn dedupe(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(item.clone()))
        .collect()
}

fn clean_column_name(raw: &str) -> String {
    let field = py::strip_brackets(raw);
    let chosen = if field.contains(':') {
        let parts: Vec<&str> = field.split(':').collect();
        parts
            .iter()
            .find(|part| !matches!(**part, "none" | "nk" | "qk" | "ok"))
            .copied()
            .unwrap_or(parts[0])
    } else {
        field
    };
    py::strip(&chosen.replace('.', " ")).to_owned()
}

fn clean_table_name(datasource: Node) -> String {
    let raw = attr(datasource, "caption")
        .or_else(|| attr(datasource, "name"))
        .unwrap_or("");
    let cleaned = raw.replace(['[', ']', '.'], "");
    py::prefix(py::strip(&cleaned), 50).to_owned()
}

fn shelf_fields(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let joined = text.replace("] [", "][");
    py::strip_brackets(&joined)
        .split("][")
        .map(|token| {
            let column = if token.contains("].[") {
                token.split("].[").last().unwrap_or(token).trim_matches(']')
            } else {
                token
            };
            clean_column_name(column)
        })
        .filter(|clean| !clean.is_empty() && clean != "Measure Names")
        .collect()
}

fn extract_fields(worksheet: Node) -> Fields {
    let mut table_name = "Data".to_owned();
    if let Some(datasource) = descendants(worksheet, "datasource").next()
        && !attr(datasource, "name")
            .unwrap_or("")
            .starts_with("Parameters")
    {
        table_name = clean_table_name(datasource);
    }
    let mut rows = Vec::new();
    for row in descendants(worksheet, "rows") {
        rows.extend(shelf_fields(&leading_text(row)));
    }
    let mut cols = Vec::new();
    for col in descendants(worksheet, "cols") {
        cols.extend(shelf_fields(&leading_text(col)));
    }
    let mut measures = Vec::new();
    for encoding in descendants(worksheet, "encoding") {
        let Some(column) = descendants(encoding, "column").next() else {
            continue;
        };
        let raw = attr(column, "name").unwrap_or("");
        let parts: Vec<&str> = raw.split("].[").collect();
        let part = if parts.len() > 1 {
            parts[parts.len() - 1].trim_matches(']')
        } else {
            py::strip_brackets(raw)
        };
        let clean = clean_column_name(part);
        if !clean.is_empty()
            && !rows.contains(&clean)
            && !cols.contains(&clean)
            && clean != "Measure Names"
        {
            measures.push(clean);
        }
    }
    Fields {
        rows: dedupe(rows),
        cols: dedupe(cols),
        measures: dedupe(measures),
        table_name,
    }
}

struct Bindings {
    alias: String,
    table: String,
    projections: Map<String, Value>,
    selects: Vec<Value>,
    names: HashSet<String>,
}

impl Bindings {
    fn select(&mut self, field: &str, is_measure: bool) {
        let reference = format!("{}.{field}", self.table);
        if !self.names.insert(reference.clone()) {
            return;
        }
        let column = json!({
            "Expression": {"SourceRef": {"Source": self.alias}},
            "Property": field,
        });
        let entry = if is_measure {
            json!({
                "Aggregation": {"Expression": {"Column": column}, "Function": 0},
                "Name": reference,
                "NativeReferenceName": field,
            })
        } else {
            json!({"Column": column, "Name": reference, "NativeReferenceName": field})
        };
        self.selects.push(entry);
    }

    fn project(&mut self, role: &str, field: &str, active: bool) {
        let mut entry = Map::new();
        entry.insert(
            "queryRef".to_owned(),
            Value::String(format!("{}.{field}", self.table)),
        );
        if active {
            entry.insert("active".to_owned(), Value::Bool(true));
        }
        if let Value::Array(items) = self
            .projections
            .entry(role.to_owned())
            .or_insert_with(|| Value::Array(Vec::new()))
        {
            items.push(Value::Object(entry));
        }
    }
}

fn data_bindings(pbi_type: &str, fields: &Fields) -> Option<(Value, Value)> {
    let table = fields.table_name.replace(['\'', '"'], "");
    let alias = table.chars().next().map_or_else(
        || "t".to_owned(),
        |first| dataviz_pycompat::py_lower(first.encode_utf8(&mut [0; 4])),
    );
    let mut bindings = Bindings {
        alias,
        table,
        projections: Map::new(),
        selects: Vec::new(),
        names: HashSet::new(),
    };
    let (rows, cols, measures) = (&fields.rows, &fields.cols, &fields.measures);
    let all = || rows.iter().chain(cols).chain(measures);
    match pbi_type {
        "pivotTable" | "tableEx" => {
            for field in rows {
                bindings.select(field, false);
                bindings.project("Rows", field, true);
            }
            for field in cols {
                bindings.select(field, false);
                bindings.project("Columns", field, true);
            }
            if pbi_type == "tableEx" {
                for field in all() {
                    bindings.select(field, false);
                    bindings.project("Values", field, false);
                }
            } else {
                for field in measures {
                    bindings.select(field, true);
                    bindings.project("Values", field, false);
                }
            }
        }
        "clusteredColumnChart"
        | "lineChart"
        | "areaChart"
        | "clusteredBarChart"
        | "scatterChart" => {
            let x_fields = if cols.is_empty() { rows } else { cols };
            let y_fields = if cols.is_empty() { measures } else { rows };
            if let Some(category) = x_fields.first() {
                bindings.select(category, false);
                bindings.project("Category", category, true);
            }
            if !y_fields.is_empty() {
                let mut metrics: Vec<&String> = y_fields
                    .iter()
                    .filter(|field| !x_fields.contains(field))
                    .collect();
                if metrics.is_empty() && !measures.is_empty() {
                    metrics = measures.iter().collect();
                }
                if let Some(metric) = metrics.first() {
                    bindings.select(metric, true);
                    bindings.project("Y", metric, false);
                }
            }
        }
        "card" => {
            if let Some(field) = measures.iter().chain(rows).chain(cols).next() {
                bindings.select(field, true);
                bindings.project("Data", field, false);
            }
        }
        _ => {
            for field in all() {
                bindings.select(field, false);
                bindings.project("Values", field, false);
            }
        }
    }
    if bindings.selects.is_empty() {
        return None;
    }
    let prototype = json!({
        "Version": 2,
        "From": [{"Name": bindings.alias, "Entity": bindings.table, "Type": 0}],
        "Select": bindings.selects,
    });
    Some((Value::Object(bindings.projections), prototype))
}

fn zone_float(zone: Node, name: &str, default: &str) -> Result<f64, Failure> {
    let raw = attr(zone, name).unwrap_or(default);
    let parsed = py::parse_float(raw).ok_or_else(|| raise("float_value", json!({"value": raw})))?;
    Ok(parsed / 100.0)
}

fn at_least(minimum: i64, value: f64) -> Result<Value, Failure> {
    if value > minimum as f64 {
        py::finite(value)
    } else {
        Ok(Value::from(minimum))
    }
}

fn legacy_visual(worksheet: Node, zone: Option<Node>, ids: &mut Ids) -> Outcome {
    let ws_name = attr(worksheet, "name").unwrap_or("Visual");
    let graph = descendants(worksheet, "style")
        .flat_map(|style| crate::xml::children(style, "graph"))
        .next();
    let mark_type = match graph
        .and_then(|node| attr(node, "type"))
        .filter(|t| !t.is_empty())
    {
        Some(kind) => kind,
        None => descendants(worksheet, "mark")
            .next()
            .map_or("bar", |mark| attr(mark, "class").unwrap_or("bar")),
    };
    let mut pbi_type = map_visual_type(mark_type);
    let fields = extract_fields(worksheet);
    if matches!(pbi_type, "tableEx" | "table") && (!fields.cols.is_empty() || fields.rows.len() > 1)
    {
        pbi_type = "pivotTable";
    }
    let bindings = data_bindings(pbi_type, &fields);
    let (x, y, w, h) = match zone {
        Some(zone) => {
            let x = zone_float(zone, "x", "2000")?;
            let y = zone_float(zone, "y", "10000")?;
            let w = zone_float(zone, "w", "60000")?;
            let h = zone_float(zone, "h", "40000")?;
            (
                py::finite(x)?,
                py::finite(y)?,
                at_least(100, w)?,
                at_least(80, h)?,
            )
        }
        None => (
            Value::from(20),
            Value::from(100),
            Value::from(600),
            Value::from(400),
        ),
    };
    let visual_id = ids.next();
    let mut single_visual = json!({
        "visualType": pbi_type,
        "drillFilterOtherVisuals": true,
        "objects": {},
        "vcObjects": {
            "title": [{
                "properties": {
                    "show": {"expr": {"Literal": {"Value": "true"}}},
                    "text": {"expr": {"Literal": {"Value": format!("'{ws_name}'")}}},
                }
            }]
        },
    });
    if let (Some((projections, prototype)), Some(target)) =
        (bindings, single_visual.as_object_mut())
    {
        target.insert("projections".to_owned(), projections);
        target.insert("prototypeQuery".to_owned(), prototype);
    }
    let visual_config = json!({
        "name": visual_id,
        "layouts": [{
            "id": 0,
            "position": {"x": x, "y": y, "z": 0, "width": w, "height": h, "tabOrder": 0},
        }],
        "singleVisual": single_visual,
    });
    Ok(json!({
        "config": py::dumps(&visual_config),
        "filters": "[]",
        "height": h,
        "width": w,
        "x": x,
        "y": y,
        "z": 0.0,
    }))
}

fn section(name: &str, page_id: String, ordinal: u64, containers: Vec<Value>) -> Value {
    json!({
        "config": "{}",
        "displayName": name,
        "displayOption": 3,
        "filters": "[]",
        "height": 720.0,
        "name": page_id,
        "ordinal": ordinal,
        "visualContainers": containers,
        "width": 1280.0,
    })
}

pub fn generate(args: &Map<String, Value>) -> Outcome {
    exact_keys(args, &["content", "id_seed"])?;
    let mut ids = Ids {
        seed: hex_bytes(text(args, "id_seed")?, 32)?,
        counter: 0,
    };
    let document = parse(text(args, "content")?)?;
    let root = document.root_element();
    let mut by_name: HashMap<&str, Node> = HashMap::new();
    for worksheet in descendants(root, "worksheet") {
        if let Some(name) = attr(worksheet, "name") {
            by_name.entry(name).or_insert(worksheet);
        }
    }
    let dashboards: Vec<Node> = descendants(root, "dashboard").collect();
    let mut sections = Vec::new();
    let mut ordinal = 0u64;
    for dashboard in &dashboards {
        let name = attr(*dashboard, "name").unwrap_or("Dashboard");
        let page_id = ids.next();
        let mut containers = Vec::new();
        for zone in descendants(*dashboard, "zone") {
            let Some(ws_name) = attr(zone, "name").filter(|name| !name.is_empty()) else {
                continue;
            };
            if ws_name.contains('\'') {
                return Err(raise("xpath_name", json!({"name": ws_name})));
            }
            if let Some(worksheet) = by_name.get(ws_name).filter(|ws| has_child_elements(**ws)) {
                containers.push(legacy_visual(*worksheet, Some(zone), &mut ids)?);
            }
        }
        sections.push(section(name, page_id, ordinal, containers));
        ordinal += 1;
    }
    let mut dashboard_names = HashSet::new();
    for dashboard in &dashboards {
        for zone in descendants(*dashboard, "zone") {
            if let Some(name) = attr(zone, "name").filter(|name| !name.is_empty()) {
                dashboard_names.insert(name);
            }
        }
    }
    for worksheet in descendants(root, "worksheet") {
        let Some(ws_name) = attr(worksheet, "name").filter(|name| !name.is_empty()) else {
            continue;
        };
        if dashboard_names.contains(ws_name) || ws_name.starts_with("tooltip") {
            continue;
        }
        let page_id = ids.next();
        let visual = legacy_visual(worksheet, None, &mut ids)?;
        sections.push(section(ws_name, page_id, ordinal, vec![visual]));
        ordinal += 1;
    }
    let config = json!({
        "version": "5.66",
        "themeCollection": {
            "baseTheme": {
                "name": "CY24SU10",
                "type": 2,
                "version": {"visual": "1.8.97", "report": "2.0.97", "page": "1.3.97"},
            }
        },
        "activeSectionIndex": 0,
        "defaultDrillFilterOtherVisuals": true,
        "linguisticSchemaSyncVersion": 2,
        "settings": {
            "useNewFilterPaneExperience": true,
            "allowChangeFilterTypes": true,
            "useStylableVisualContainerHeader": true,
            "queryLimitOption": 6,
            "exportDataMode": 1,
            "useDefaultAggregateDisplayName": true,
            "useEnhancedTooltips": true,
        },
    });
    Ok(json!({
        "config": py::dumps(&config),
        "layoutOptimization": 0,
        "resourcePackages": [{
            "resourcePackage": {
                "disabled": false,
                "items": [{"name": "CY24SU10", "path": "BaseThemes/CY24SU10.json", "type": 202}],
                "name": "SharedResources",
                "type": 2,
            }
        }],
        "sections": sections,
    }))
}
