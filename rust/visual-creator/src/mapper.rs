use std::collections::HashSet;

use serde_json::{Map, Value, json};

use dataviz_pycompat::truthy;

use crate::py::{Res, dedup, get_or, list_or_empty, py_str, str_items};
use crate::text::{casefold, lower, quote_literal, strip_brackets};

pub const SCHEMA: &str = "https:\x2f\x2fdeveloper.microsoft.com/json-schemas/fabric/item/report/definition/visualContainer/2.5.0/schema.json";

const CHART_TYPES: [&str; 4] = ["columnChart", "lineChart", "areaChart", "clusteredBarChart"];
const GEO_PROXIES: [&str; 4] = ["State", "City", "Region", "Postal Code"];

fn chart_map(tableau_type: &str) -> &'static str {
    match tableau_type {
        "bar" | "gantt" | "bullet" | "boxplot" => "clusteredBarChart",
        "line" => "lineChart",
        "pie" => "pieChart",
        "scatter" | "circle" => "scatterChart",
        "text" | "text-table" | "square" | "highlight" => "pivotTable",
        "area" => "areaChart",
        "automatic" | "histogram" => "columnChart",
        "multipolygon" | "polygon" => "filledMap",
        "point" | "geography" | "map" => "map",
        "heat" => "matrix",
        _ => "pivotTable",
    }
}

fn contains_any(field: &str, needles: [&str; 2]) -> bool {
    needles.iter().any(|needle| field.contains(needle))
}

pub fn map_visual_type(sheet: &Map<String, Value>) -> Res<String> {
    let Some(raw_type) = sheet.get("Tipo_Visual") else {
        return Ok("pivotTable".to_owned());
    };
    let tableau_type = lower(&py_str(raw_type)?);
    let null = Value::Null;
    let is_set = |key: &str| truthy(get_or(sheet, key, &null));

    if tableau_type == "text" || tableau_type == "text-table" {
        let has_rows = is_set("Campos_Filas");
        let has_columns = is_set("Campos_Columnas");
        if !has_rows && !has_columns {
            if list_or_empty(sheet, "Campos_Medidas")?.len() == 1 {
                return Ok("card".to_owned());
            }
            if is_set("Texto_Titulo") {
                return Ok("textbox".to_owned());
            }
        }
        let kind = if has_rows && has_columns {
            "pivotTable"
        } else {
            "tableEx"
        };
        return Ok(kind.to_owned());
    }

    let mut fields = Vec::new();
    for item in list_or_empty(sheet, "Campos_Filas")?
        .iter()
        .chain(list_or_empty(sheet, "Campos_Columnas")?)
    {
        fields.push(lower(&py_str(item)?));
    }
    let has_measure = is_set("Campos_Medidas");
    let has_latitude = fields
        .iter()
        .any(|f| contains_any(f, ["latitude", "latitud"]));
    let has_longitude = fields
        .iter()
        .any(|f| contains_any(f, ["longitude", "longitud"]));
    let has_date = fields.iter().any(|f| contains_any(f, ["date", "fecha"]));

    if tableau_type != "automatic" && tableau_type != "auto" {
        if tableau_type == "circle" && has_date && has_measure {
            return Ok("lineChart".to_owned());
        }
        if tableau_type == "line" && !has_date {
            return Ok("clusteredBarChart".to_owned());
        }
        return Ok(chart_map(&tableau_type).to_owned());
    }

    let kind = if has_latitude && has_longitude {
        "map"
    } else if has_date && has_measure {
        "lineChart"
    } else if !fields.is_empty() && has_measure {
        let measure_rows = is_set("Campos_Medidas_Filas");
        let measure_columns = is_set("Campos_Medidas_Columnas");
        if is_set("Campos_Filas") && (measure_columns || !measure_rows) {
            "clusteredBarChart"
        } else {
            "columnChart"
        }
    } else if has_measure {
        "card"
    } else {
        "pivotTable"
    };
    Ok(kind.to_owned())
}

pub struct Mapper<'a> {
    pub sheet: &'a Map<String, Value>,
    pub tabla_pbi: Option<&'a str>,
    pub columnas: &'a Map<String, Value>,
    pub measures: &'a Map<String, Value>,
    pub pbi_type: &'a str,
    pub dropped_fields: Vec<String>,
    pub all_filters: Vec<Value>,
    names: std::vec::IntoIter<String>,
}

fn source_ref(entity: &str) -> Value {
    json!({"SourceRef": {"Entity": entity}})
}

fn literal(value: &str) -> Value {
    json!({"expr": {"Literal": {"Value": value}}})
}

fn solid(color: &str) -> Value {
    json!({"solid": {"color": literal(color)}})
}

fn projections(items: &[Value]) -> Value {
    json!({"projections": items})
}

fn first(items: &[Value]) -> &[Value] {
    &items[..items.len().min(1)]
}

fn query_ref(projection: &Value) -> Option<&str> {
    projection.get("queryRef").and_then(Value::as_str)
}

fn unique_projections(groups: &[&[Value]]) -> Vec<Value> {
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for projection in groups.iter().flat_map(|group| group.iter()) {
        if let Some(reference) = query_ref(projection)
            && seen.insert(reference.to_owned())
        {
            unique.push(projection.clone());
        }
    }
    unique
}

fn column_projections(items: &[Value]) -> Vec<Value> {
    items
        .iter()
        .filter(|p| {
            p.get("field")
                .and_then(Value::as_object)
                .is_some_and(|f| f.contains_key("Column"))
        })
        .cloned()
        .collect()
}

fn projection_property(projection: &Value) -> String {
    let field = projection.get("field");
    let property = |path: &[&str]| {
        let mut node = field;
        for key in path {
            node = node.and_then(|n| n.get(*key));
        }
        node.and_then(Value::as_str).unwrap_or_default().to_owned()
    };
    let has = |key: &str| field.and_then(|f| f.get(key)).is_some();
    if has("Measure") {
        property(&["Measure", "Property"])
    } else if has("Column") {
        property(&["Column", "Property"])
    } else {
        property(&["Aggregation", "Expression", "Column", "Property"])
    }
}

impl<'a> Mapper<'a> {
    pub fn new(
        sheet: &'a Map<String, Value>,
        tabla_pbi: Option<&'a str>,
        columnas: &'a Map<String, Value>,
        measures: &'a Map<String, Value>,
        pbi_type: &'a str,
        dropped_fields: Vec<String>,
        filter_names: Vec<String>,
    ) -> Self {
        Self {
            sheet,
            tabla_pbi,
            columnas,
            measures,
            pbi_type,
            dropped_fields,
            all_filters: Vec::new(),
            names: filter_names.into_iter(),
        }
    }

    fn entity(&self) -> &'a str {
        match self.tabla_pbi {
            Some(table) if !table.is_empty() => table,
            _ => "TablaDesconocida",
        }
    }

    fn next_name(&mut self) -> Res<String> {
        self.names.next().ok_or("filter_name_pool_exhausted")
    }

    fn column(&self, key: &str) -> Option<&'a str> {
        self.columnas.get(key).and_then(Value::as_str)
    }

    fn measure(&self, key: &str) -> Option<&'a str> {
        self.measures.get(key).and_then(Value::as_str)
    }

    fn kind(&self, pbi_field: &str) -> Option<&'a str> {
        self.column(&format!("__kind__:{}", lower(pbi_field)))
    }

    fn has_metadata(&self) -> bool {
        self.columnas.keys().any(|key| key.starts_with("__kind__:"))
    }

    fn column_entries(&self) -> impl Iterator<Item = (&'a String, &'a str)> + use<'a> {
        let columnas: &'a Map<String, Value> = self.columnas;
        columnas
            .iter()
            .map(|(k, v)| (k, v.as_str().unwrap_or_default()))
    }

    fn drop_field(&mut self, tableau_field: &str) -> Option<String> {
        self.dropped_fields.push(tableau_field.to_owned());
        None
    }

    pub fn get_pbi_field_name(&mut self, tableau_field: &str) -> Res<Option<String>> {
        let clean = strip_brackets(tableau_field);
        if let Some(value) = self.column(&clean) {
            return Ok(Some(value.to_owned()));
        }
        let mut candidate = clean.clone();
        if candidate.contains("federated.")
            && let Some(part) = candidate.split('.').rev().find(|p| p.contains(':'))
        {
            candidate = part.to_owned();
        }
        if candidate.contains(':') {
            let parts: Vec<&str> = candidate.split(':').collect();
            if parts.len() >= 2 {
                let chosen = if parts.len() >= 3 {
                    parts[1]
                } else {
                    parts[parts.len() - 1]
                };
                candidate = chosen.to_owned();
            }
        }
        if let Some(value) = self.column(&candidate) {
            return Ok(Some(value.to_owned()));
        }
        let candidate_lower = lower(&candidate);
        let clean_lower = lower(&clean);
        for (key, value) in self.column_entries() {
            let key_lower = lower(key);
            if key_lower == candidate_lower || key_lower == clean_lower {
                return Ok(Some(value.to_owned()));
            }
        }
        if !self.measures.is_empty()
            && let Some(mapped) = self.measure(&clean)
        {
            if self.has_metadata() && !self.kind(mapped).is_some_and(|k| !k.is_empty()) {
                return Ok(self.drop_field(tableau_field));
            }
            return Ok(Some(mapped.to_owned()));
        }
        if clean_lower == "latitude (generated)" || clean_lower == "longitude (generated)" {
            for proxy in GEO_PROXIES {
                let proxy_lower = lower(proxy);
                for (key, value) in self.column_entries() {
                    if lower(key) == proxy_lower {
                        return Ok(Some(value.to_owned()));
                    }
                }
            }
        }
        Ok(self.drop_field(tableau_field))
    }

    fn resolved_field(&mut self, tableau_field: &str) -> Res<Option<String>> {
        Ok(self
            .get_pbi_field_name(tableau_field)?
            .filter(|field| !field.is_empty()))
    }

    fn display_label(&self, tableau_field: &str, fallback: &str) -> Res<String> {
        let Some(Value::Object(labels)) = self.sheet.get("Etiquetas_Campos") else {
            return Ok(fallback.to_owned());
        };
        let clean_lower = lower(&strip_brackets(tableau_field));
        for (field, label) in labels {
            if lower(field) == clean_lower && truthy(label) {
                return py_str(label);
            }
        }
        Ok(fallback.to_owned())
    }

    fn build_column_projection(&mut self, tableau_field: &str) -> Res<Option<Value>> {
        let Some(pbi_field) = self.resolved_field(tableau_field)? else {
            return Ok(None);
        };
        if self.kind(&pbi_field) == Some("measure") {
            self.dropped_fields.push(tableau_field.to_owned());
            return Ok(None);
        }
        let entity = self.entity();
        let field_def =
            json!({"Column": {"Expression": source_ref(entity), "Property": pbi_field}});
        let name = self.next_name()?;
        self.all_filters
            .push(json!({"name": name, "field": field_def, "type": "Categorical"}));
        Ok(Some(json!({
            "field": field_def,
            "queryRef": format!("{entity}.{pbi_field}"),
            "nativeQueryRef": self.display_label(tableau_field, &pbi_field)?,
            "active": true,
        })))
    }

    fn build_aggregation_projection(&mut self, tableau_field: &str) -> Res<Option<Value>> {
        let Some(pbi_field) = self.resolved_field(tableau_field)? else {
            return Ok(None);
        };
        if self.kind(&pbi_field) == Some("measure") {
            return self.build_measure_projection(&pbi_field).map(Some);
        }
        let entity = self.entity();
        let field_def = json!({"Aggregation": {
            "Expression": {"Column": {"Expression": source_ref(entity), "Property": pbi_field}},
            "Function": 0,
        }});
        let name = self.next_name()?;
        self.all_filters
            .push(json!({"name": name, "field": field_def, "type": "Advanced"}));
        Ok(Some(json!({
            "field": field_def,
            "queryRef": format!("Sum({entity}.{pbi_field})"),
            "nativeQueryRef": self.display_label(tableau_field, &format!("Sum de {pbi_field}"))?,
            "active": true,
        })))
    }

    fn build_measure_projection(&self, measure_name: &str) -> Res<Value> {
        let entity = self.entity();
        Ok(json!({
            "field": {"Measure": {"Expression": source_ref(entity), "Property": measure_name}},
            "queryRef": format!("{entity}.{measure_name}"),
            "nativeQueryRef": self.display_label(measure_name, measure_name)?,
            "active": true,
        }))
    }

    fn build_encoding_projection(&mut self, tableau_field: &str) -> Res<Option<Value>> {
        let clean = strip_brackets(tableau_field);
        if !self.measures.is_empty()
            && let Some(mapped) = self.measures.get(&clean)
        {
            let mapped = mapped.as_str().ok_or("unsupported_measures_map")?;
            return self.build_measure_projection(mapped).map(Some);
        }
        let measure_fields: HashSet<String> = str_items(self.sheet, "Campos_Medidas")?
            .into_iter()
            .map(|field| lower(&strip_brackets(field)))
            .collect();
        if measure_fields.contains(&lower(&clean)) {
            return self.build_aggregation_projection(tableau_field);
        }
        self.build_column_projection(tableau_field)
    }

    fn encoding_projections(&mut self, roles: &[&str]) -> Res<Vec<Value>> {
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        let sheet: &'a Map<String, Value> = self.sheet;
        let Some(Value::Object(encodings)) = sheet.get("Encodings") else {
            return Ok(result);
        };
        for role in roles {
            let Some(Value::Array(fields)) = encodings.get(*role) else {
                continue;
            };
            for field in fields.iter().filter_map(Value::as_str) {
                if let Some(projection) = self.build_encoding_projection(field)?
                    && let Some(reference) = query_ref(&projection)
                    && seen.insert(reference.to_owned())
                {
                    result.push(projection);
                }
            }
        }
        Ok(result)
    }

    fn build_value_projection(&mut self, measure_name: &str) -> Res<Option<Value>> {
        let clean = strip_brackets(measure_name);
        let mapped = if self.measures.is_empty() {
            None
        } else {
            self.measure(&clean)
        };
        if let Some(mapped) = mapped.filter(|m| !m.is_empty())
            && (self.kind(mapped) == Some("measure") || !self.has_metadata())
        {
            return self.build_measure_projection(mapped).map(Some);
        }
        self.build_aggregation_projection(measure_name)
    }

    fn add_categorical_filters(&mut self) -> Res<()> {
        let entity = self.entity();
        let filters = list_or_empty(self.sheet, "Filtros")?;
        let empty_list = Value::Array(Vec::new());
        let empty_str = Value::String(String::new());
        for filter in filters {
            let Some(filter) = filter.as_object() else {
                continue;
            };
            let values = get_or(filter, "values", &empty_list);
            if filter.get("kind").and_then(Value::as_str) != Some("categorical") || !truthy(values)
            {
                continue;
            }
            let Value::Array(values) = values else {
                return Err("unsupported_filter_values");
            };
            let tableau_field_name = py_str(get_or(filter, "field", &empty_str))?;
            let clean_field_name = strip_brackets(&tableau_field_name);
            let Some(field_name) = self.resolved_field(&tableau_field_name)? else {
                continue;
            };
            let mapped_measure = if self.measures.is_empty() {
                None
            } else {
                self.measure(&clean_field_name)
            };
            let actual_kind = self.kind(&field_name);
            if self.has_metadata() && actual_kind.is_none() {
                continue;
            }
            if matches!(actual_kind, Some("measure" | "calculatedcolumn")) {
                continue;
            }
            let mut field_kind = "Column";
            if actual_kind.is_none()
                && let Some(mapped) = mapped_measure.filter(|m| !m.is_empty())
            {
                if !self.column_entries().any(|(_, value)| value == mapped) {
                    continue;
                }
                field_kind = "Measure";
            }
            let mut literal_values = Vec::new();
            for value in values {
                let text = py_str(value)?;
                if lower(&text) == "%null%" {
                    literal_values.push("null".to_owned());
                    literal_values.push("''".to_owned());
                } else {
                    literal_values.push(quote_literal(&text));
                }
            }
            let in_condition = json!({"In": {
                "Expressions": [{field_kind: {"Expression": {"SourceRef": {"Source": "t"}}, "Property": field_name}}],
                "Values": literal_values.iter().map(|v| json!([{"Literal": {"Value": v}}])).collect::<Vec<_>>(),
            }});
            let condition = if filter.get("operator").and_then(Value::as_str) == Some("exclude") {
                json!({"Not": {"Expression": in_condition}})
            } else {
                in_condition
            };
            let name = self.next_name()?;
            self.all_filters.push(json!({
                "name": name,
                "field": {field_kind: {"Expression": source_ref(entity), "Property": field_name}},
                "type": "Categorical",
                "filter": {
                    "Version": 2,
                    "From": [{"Name": "t", "Entity": entity, "Type": 0}],
                    "Where": [{"Condition": condition}],
                },
                "howCreated": "User",
            }));
        }
        Ok(())
    }

    fn projections_for(&mut self, key: &str) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        for field in str_items(self.sheet, key)? {
            if let Some(projection) = self.build_column_projection(field)? {
                out.push(projection);
            }
        }
        Ok(out)
    }

    pub fn get_visual_json(&mut self, visual_id: &Value, position: [&Value; 5]) -> Res<Value> {
        let [x, y, w, h, z] = position;
        self.all_filters.clear();
        let rows = self.projections_for("Campos_Filas")?;
        let cols = self.projections_for("Campos_Columnas")?;
        let mut vals = Vec::new();
        for measure in str_items(self.sheet, "Campos_Medidas")? {
            if let Some(projection) = self.build_value_projection(measure)? {
                vals.push(projection);
            }
        }
        let mut axis_items = str_items(self.sheet, "Campos_Medidas_Filas")?;
        axis_items.extend(str_items(self.sheet, "Campos_Medidas_Columnas")?);
        let axis_names = dedup(axis_items);
        let mut axis_vals = Vec::new();
        for name in axis_names.iter().copied() {
            if let Some(projection) = self.build_value_projection(name)? {
                axis_vals.push(projection);
            }
        }
        if axis_vals.is_empty() {
            axis_vals = vals.clone();
        }
        self.add_categorical_filters()?;
        let color = self.encoding_projections(&["color"])?;
        let detail = self.encoding_projections(&["detail", "lod"])?;
        let size = self.encoding_projections(&["size"])?;
        let tooltip = self.encoding_projections(&["tooltip", "text"])?;
        let path = self.encoding_projections(&["path"])?;

        let mut query_state = Map::new();
        let mut put = |key: &str, items: &[Value]| {
            query_state.insert(key.to_owned(), projections(items));
        };
        let pbi_type = self.pbi_type;
        let category = if rows.is_empty() {
            first(&cols)
        } else {
            first(&rows)
        };
        let rows_cols: Vec<Value> = rows.iter().chain(&cols).cloned().collect();
        match pbi_type {
            "tableEx" => put("Values", &unique_projections(&[&rows, &cols, &vals])),
            "pieChart" => {
                put("Category", first(&rows_cols));
                put("Y", first(&vals));
            }
            "card" => put("Values", first(&vals)),
            t if CHART_TYPES.contains(&t) => {
                let small_multiples =
                    !rows.is_empty() && !cols.is_empty() && !axis_names.is_empty();
                let series_base: &[Value] = if small_multiples || rows.is_empty() {
                    &[]
                } else {
                    &cols
                };
                put("Category", category);
                put("Y", &axis_vals);
                put(
                    "Series",
                    &unique_projections(&[
                        series_base,
                        &column_projections(&color),
                        &column_projections(&path),
                    ]),
                );
                if small_multiples {
                    put("SmallMultiples", first(&cols));
                }
                if !tooltip.is_empty() {
                    put("Tooltips", &tooltip);
                }
            }
            "scatterChart" => {
                let (category, x_proj, y_proj) = if cols.is_empty() {
                    let y_proj = if vals.len() > 1 {
                        &vals[1..2]
                    } else {
                        first(&vals)
                    };
                    (first(&rows), first(&vals), y_proj)
                } else {
                    let y_proj = if rows.is_empty() {
                        first(&vals)
                    } else {
                        first(&rows)
                    };
                    (first(&cols), first(&cols), y_proj)
                };
                put("Category", category);
                put("X", x_proj);
                put("Y", y_proj);
                if !size.is_empty() {
                    put("Size", first(&size));
                }
                if !color.is_empty() {
                    put("Legend", first(&color));
                }
                if !detail.is_empty() {
                    put("Details", &detail);
                }
                if !tooltip.is_empty() {
                    put("Tooltips", &tooltip);
                }
            }
            "map" => {
                put("Category", first(&rows_cols));
                put(
                    "Size",
                    if size.is_empty() {
                        first(&vals)
                    } else {
                        first(&size)
                    },
                );
                if !color.is_empty() {
                    put("Legend", first(&color));
                }
                if !tooltip.is_empty() {
                    put("Tooltips", &tooltip);
                }
            }
            "filledMap" => {
                put("Category", first(&rows_cols));
                put("Y", first(&vals));
                let categorical_color = column_projections(&color);
                if !categorical_color.is_empty() {
                    put("Series", first(&categorical_color));
                }
                if !tooltip.is_empty() {
                    put("Tooltips", &tooltip);
                }
            }
            _ => {
                put("Rows", &rows);
                put("Columns", &cols);
                put("Values", &vals);
            }
        }

        let mut visual = Map::new();
        if pbi_type == "textbox" {
            let empty = Value::String(String::new());
            let text = get_or(self.sheet, "Texto_Titulo", &empty).clone();
            visual.insert("visualType".into(), json!("textbox"));
            visual.insert("objects".into(), textbox_objects(text, &json!("12pt")));
        } else {
            visual.insert("visualType".into(), json!(pbi_type));
            visual.insert("query".into(), json!({"queryState": query_state}));
        }
        visual.insert("drillFilterOtherVisuals".into(), json!(true));

        let order = match self.sheet.get("Orden") {
            Some(value) if truthy(value) => value
                .as_object()
                .ok_or("unsupported_order_contract")?
                .clone(),
            _ => Map::new(),
        };
        let empty = Value::String(String::new());
        let order_field = py_str(get_or(&order, "Campo", &empty))?;
        let mapped_order = if order_field.is_empty() {
            None
        } else {
            self.get_pbi_field_name(&order_field)?
        };
        if let Some(mapped) = mapped_order.filter(|m| !m.is_empty())
            && pbi_type != "textbox"
        {
            let target = casefold(&mapped);
            let found = vals
                .iter()
                .chain(&rows)
                .chain(&cols)
                .find(|p| casefold(&projection_property(p)) == target);
            if let Some(projection) = found
                && let Some(Value::Object(query)) = visual.get_mut("query")
            {
                let direction = order
                    .get("Direccion")
                    .cloned()
                    .unwrap_or_else(|| json!("Ascending"));
                query.insert(
                    "sortDefinition".into(),
                    json!({"sort": [{"field": projection["field"], "direction": direction}], "isDefaultSort": true}),
                );
            }
        }

        if pbi_type == "pivotTable" && !rows.is_empty() {
            let levels: Vec<Value> = rows
                .iter()
                .enumerate()
                .map(|(i, row)| {
                    let mut level = json!({"queryRefs": [row["queryRef"]], "isPinned": true});
                    if i > 0 {
                        level["isCollapsed"] = json!(true);
                    }
                    level
                })
                .collect();
            visual.insert(
                "expansionStates".into(),
                json!([{"roles": ["Rows"], "levels": levels, "root": {}}]),
            );
        }

        if pbi_type == "pivotTable" || pbi_type == "tableEx" {
            visual.insert(
                "objects".into(),
                json!({
                    "columnHeaders": [{"properties": {"fontColor": solid("'#FFFFFF'"), "backColor": solid("'#79477F'")}}],
                    "grid": [{"properties": {"gridVertical": literal("true"), "gridHorizontal": literal("true")}}],
                }),
            );
        }
        if pbi_type == "card" {
            visual.insert(
                "objects".into(),
                json!({
                    "labels": [{"properties": {"labelDisplayUnits": literal("1D"), "fontSize": literal("22D")}}],
                    "categoryLabels": [{"properties": {"show": literal("false")}}],
                }),
            );
        }
        if CHART_TYPES.contains(&pbi_type) {
            let hidden = json!([{"properties": {"showAxisTitle": literal("false")}}]);
            let objects = visual.entry("objects").or_insert_with(|| json!({}));
            if let Some(objects) = objects.as_object_mut() {
                objects.insert("categoryAxis".into(), hidden.clone());
                objects.insert("valueAxis".into(), hidden);
            }
        }
        visual.entry("objects").or_insert_with(|| json!({}));

        let mut result = Map::new();
        result.insert("$schema".into(), json!(SCHEMA));
        result.insert("name".into(), visual_id.clone());
        result.insert(
            "position".into(),
            json!({"x": x, "y": y, "z": z, "height": h, "width": w, "tabOrder": 1}),
        );
        if pbi_type == "textbox" {
            result.insert("visual".into(), Value::Object(visual));
            return Ok(Value::Object(result));
        }
        let title = self.title()?;
        visual.insert(
            "visualContainerObjects".into(),
            json!({
                "title": [{"properties": {
                    "text": literal(&format!("'{title}'")),
                    "show": literal("true"),
                    "titleWrap": literal("true"),
                    "fontColor": solid("'#79477F'"),
                    "alignment": literal("'left'"),
                    "fontSize": literal("10D"),
                }}],
                "background": [{"properties": {"show": literal("true"), "transparency": literal("0D")}}],
            }),
        );
        result.insert("visual".into(), Value::Object(visual));
        if !self.all_filters.is_empty() {
            result.insert("filterConfig".into(), json!({"filters": self.all_filters}));
        }
        Ok(Value::Object(result))
    }

    fn title(&self) -> Res<String> {
        let sheet = self.sheet;
        let pick = |key: &str| sheet.get(key).filter(|v| truthy(v));
        let default = json!("Visual");
        let value = pick("Texto_Titulo")
            .or_else(|| pick("Nombre_Hoja"))
            .unwrap_or_else(|| get_or(sheet, "Nombre", &default));
        py_str(value)
    }
}

pub fn textbox_objects(text: Value, font_size: &Value) -> Value {
    json!({"general": [{"properties": {"paragraphs": [{
        "textRuns": [{
            "value": text,
            "textStyle": {"fontFamily": "Tableau Book", "fontSize": font_size, "fontWeight": "bold"},
        }],
        "horizontalTextAlignment": "center",
    }]}}]})
}

pub fn literal_expr(value: &str) -> Value {
    literal(value)
}

pub fn solid_color(value: &str) -> Value {
    solid(value)
}
