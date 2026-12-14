use serde_json::{Map, Value, json};

use crate::model::{Fail, Res, object, reject};
use crate::pyrepr::{iterate, text};

const MEASURE_APPROXIMATION: &str =
    "medidas inventariadas a nivel workbook; la matriz no las vincula a un visual específico";
const GROUPING_APPROXIMATION: &str =
    "la matriz Gate 0 no inventaría filas/jerarquías; brecha de derivación por visual";
const MATRIX_GROUPING_APPROXIMATION: &str = "agrupaciones (filas/jerarquías) no inventariadas por la matriz Gate 0; brecha de derivación por visual";

fn required<'a>(map: &'a Map<String, Value>, key: &'static str) -> Res<&'a Value> {
    map.get(key)
        .ok_or_else(|| Fail::Oracle("KeyError", key.to_owned()))
}

fn items(map: &Map<String, Value>, key: &str) -> Res<Vec<Value>> {
    match map.get(key) {
        None => Ok(Vec::new()),
        Some(value) => iterate(value).ok_or(Fail::Reject("not_iterable")),
    }
}

fn lookup(map: &Map<String, Value>, key: &str) -> Value {
    map.get(key).cloned().unwrap_or_else(|| json!(""))
}

pub fn derive(case: &Value) -> Res<Value> {
    let case = object(case, "case_not_object")?;
    let source = object(required(case, "source")?, "source_not_object")?;
    let target = object(required(case, "target")?, "target_not_object")?;
    let mut statuses: Map<String, Value> = Map::new();
    for item in items(target, "calculationStatuses")? {
        if let Value::Object(map) = &item
            && let Some(Value::String(name)) = map.get("name")
        {
            statuses.insert(name.clone(), item.clone());
        }
    }
    let mut supported: Vec<String> = statuses
        .iter()
        .filter(|(_, status)| status.get("status").and_then(Value::as_str) == Some("supported"))
        .map(|(name, _)| name.clone())
        .collect();
    supported.sort();
    let mut filters: Map<String, Value> = Map::new();
    for occurrence in items(source, "filterOccurrences")? {
        let occurrence = object(&occurrence, "occurrence_not_object")?;
        let worksheet = text(&lookup(occurrence, "worksheet"));
        let field = text(&lookup(occurrence, "field"));
        if let Value::Array(list) = filters.entry(worksheet).or_insert_with(|| json!([])) {
            list.push(Value::String(field));
        }
    }
    let mut visuals = Vec::new();
    for worksheet in items(source, "worksheetNames")? {
        let worksheet = text(&worksheet);
        let occurrences = filters
            .get(&worksheet)
            .cloned()
            .unwrap_or_else(|| json!([]));
        visuals.push(json!({
            "worksheet": worksheet,
            "calculatedMeasures": {
                "derivableFromMatrix": false,
                "workbookSupportedSet": supported,
                "approximation": MEASURE_APPROXIMATION,
            },
            "filters": {"derivableFromMatrix": true, "occurrences": occurrences},
            "groupings": {"derivableFromMatrix": false, "approximation": GROUPING_APPROXIMATION},
        }));
    }
    Ok(json!({
        "sourceFile": lookup(case, "sourceFile"),
        "minimumSetCategories": ["calculatedMeasures", "filters", "groupings"],
        "visuals": visuals,
    }))
}

pub fn build(matrix: &Value) -> Res<Value> {
    let matrix = object(matrix, "matrix_not_object")?;
    let Some(cases) = iterate(required(matrix, "cases")?) else {
        return reject("not_iterable");
    };
    let cases = cases.iter().map(derive).collect::<Res<Vec<Value>>>()?;
    Ok(json!({
        "cases": cases,
        "approximations": [MEASURE_APPROXIMATION, MATRIX_GROUPING_APPROXIMATION],
    }))
}
