use crate::model::{
    CaseInput, CaseState, Fail, MAX_JSON_DEPTH, MAX_JSON_NODES, MAX_STRING, MISSING_FILES_ERROR,
    PENDING_OPERATOR_CAUSE, PENDING_OPERATOR_NOTE, PENDING_OPERATOR_STATUS, Res, SCHEMA_VERSION,
    Work, reject,
};
use dataviz_dax_query_generator::{VisualDaxQuery, generate_dax_queries};
use dataviz_json::Limits;
use dataviz_pycompat::{is_space, strip};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

pub struct PendingCaseResult {
    pub case_id: String,
    pub queries: Vec<VisualDaxQuery>,
    pub payload_sha256: Option<String>,
    pub error: Option<String>,
}

impl PendingCaseResult {
    pub fn to_demo_value(&self) -> Value {
        let queries_json: Vec<Value> = self
            .queries
            .iter()
            .map(|q| {
                json!({
                    "visual_id": q.visual_id,
                    "measure": q.measure,
                    "dax": q.dax,
                })
            })
            .collect();
        json!({
            "status": PENDING_OPERATOR_STATUS,
            "cause": PENDING_OPERATOR_CAUSE,
            "query_count": queries_json.len(),
            "queries": queries_json,
            "payload_sha256": self.payload_sha256,
            "error": self.error,
        })
    }

    pub fn to_case_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("case_id".to_owned(), Value::String(self.case_id.clone()));
        if let Value::Object(demo_fields) = self.to_demo_value() {
            map.extend(demo_fields);
        }
        Value::Object(map)
    }
}

fn identifier(token: &str) -> String {
    let value = strip(token);
    if value.starts_with('\'') && value.ends_with('\'') {
        if value.len() >= 2 {
            return value[1..value.len() - 1].replace("''", "'");
        }
        return String::new();
    }
    value.to_owned()
}

fn match_table_line(line: &str) -> Option<String> {
    let after = line.strip_prefix("table")?;
    let mut chars = after.chars();
    let first = chars.next()?;
    if !is_space(first) {
        return None;
    }
    chars.next()?;
    let rest = strip(after);
    if rest.is_empty() {
        return Some(String::new());
    }
    Some(identifier(rest))
}

fn match_column_line(line: &str) -> Option<String> {
    let trimmed = line.trim_start_matches(is_space);
    let after = trimmed.strip_prefix("column")?;
    let mut chars = after.chars();
    let first = chars.next()?;
    if !is_space(first) {
        return None;
    }
    chars.next()?;
    let rest = after.trim_start_matches(is_space);
    if rest.is_empty() {
        return Some(String::new());
    }
    let mut rest_chars = rest.char_indices();
    rest_chars.next();
    let token = if let Some((eq_pos, _)) = rest_chars.find(|&(_, ch)| ch == '=') {
        &rest[..eq_pos]
    } else {
        rest
    };
    Some(identifier(token))
}

fn match_annotation_line(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(is_space);
    let after_ann = trimmed.strip_prefix("annotation")?;
    if !after_ann.chars().next().is_some_and(is_space) {
        return None;
    }
    let after_ws = after_ann.trim_start_matches(is_space);
    let after_name = after_ws.strip_prefix("PBI_Bridge_CaseOriginal")?;
    let after_name_ws = after_name.trim_start_matches(is_space);
    let after_eq = after_name_ws.strip_prefix('=')?;
    if after_eq.is_empty() {
        return None;
    }
    Some(strip(after_eq))
}

pub fn discover_case_surrogates(
    tmdl_files: &[String],
    work: &mut Work,
) -> Res<HashMap<(String, String), String>> {
    let limits = Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let mut mappings: HashMap<(String, String), String> = HashMap::new();
    for content in tmdl_files {
        work.tick()?;
        let mut table = String::new();
        let mut current_column = String::new();
        for raw_line in content.split(['\n', '\x1c', '\x1d', '\x1e']) {
            work.tick()?;
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if let Some(t) = match_table_line(line) {
                table = t;
                current_column.clear();
                continue;
            }
            if let Some(c) = match_column_line(line) {
                current_column = c;
                continue;
            }
            if let Some(raw_ann) = match_annotation_line(line) {
                if table.is_empty() || current_column.is_empty() {
                    continue;
                }
                let parsed = dataviz_json::parse(raw_ann.as_bytes(), &limits)
                    .map_err(|_| Fail::Reject("invalid_case_surrogate_annotation"))?;
                let Some(original) = parsed.as_str() else {
                    return reject("invalid_case_surrogate_annotation");
                };
                if original.is_empty() {
                    return reject("invalid_case_surrogate_annotation");
                }
                let key = (table.clone(), original.to_owned());
                if let Some(previous) = mappings.get(&key)
                    && previous != &current_column
                {
                    return reject("ambiguous_case_surrogate");
                }
                mappings.insert(key, current_column.clone());
            }
        }
    }
    Ok(mappings)
}

pub fn pending_for_case(case: &CaseInput, work: &mut Work) -> Res<PendingCaseResult> {
    work.tick()?;
    let mut surrogates = discover_case_surrogates(&case.tmdl_files, work)?;
    for (k, v) in &case.case_surrogates {
        if let Some(prev) = surrogates.get(k)
            && prev != v
        {
            return reject("ambiguous_case_surrogate");
        }
        surrogates.insert(k.clone(), v.clone());
    }
    match &case.state {
        CaseState::Missing => Ok(PendingCaseResult {
            case_id: case.case_id.clone(),
            queries: Vec::new(),
            payload_sha256: case.payload_sha256.clone(),
            error: Some(MISSING_FILES_ERROR.to_owned()),
        }),
        CaseState::Error(err) => Ok(PendingCaseResult {
            case_id: case.case_id.clone(),
            queries: Vec::new(),
            payload_sha256: case.payload_sha256.clone(),
            error: Some(err.clone()),
        }),
        CaseState::Ready {
            visuals,
            known_measures,
        } => {
            let queries = generate_dax_queries(visuals, known_measures, &surrogates, work)?;
            Ok(PendingCaseResult {
                case_id: case.case_id.clone(),
                queries,
                payload_sha256: case.payload_sha256.clone(),
                error: None,
            })
        }
    }
}

pub fn build_pending_dax_report(
    generated_at: &str,
    cases: &[CaseInput],
    work: &mut Work,
) -> Res<Value> {
    let mut order: Vec<usize> = (0..cases.len()).collect();
    order.sort_by(|&a, &b| cases[a].case_id.cmp(&cases[b].case_id));
    let mut demos = Map::with_capacity(cases.len());
    for idx in order {
        let case = &cases[idx];
        let pending = pending_for_case(case, work)?;
        demos.insert(case.case_id.clone(), pending.to_demo_value());
    }
    Ok(json!({
        "schema_version": SCHEMA_VERSION,
        "generated_at": generated_at,
        "operator_status": PENDING_OPERATOR_STATUS,
        "cause": PENDING_OPERATOR_CAUSE,
        "note": PENDING_OPERATOR_NOTE,
        "demos": Value::Object(demos),
    }))
}

#[cfg(test)]
mod tests {
    use crate::run;
    use serde_json::{Value, json};

    fn pending_case_request(visuals: Value, tmdl_files: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "protocol": crate::PROTOCOL,
            "op": "pending_for_case",
            "case": {
                "case_id": "demo",
                "state": "ready",
                "payload_sha256": null,
                "error": null,
                "visuals": visuals,
                "metrics": ["total_amount"],
                "case_surrogates": [],
                "tmdl_files": tmdl_files
            }
        }))
        .unwrap()
    }

    #[test]
    fn daily_forecast_bounds_end_relative_to_period_start() {
        let visuals = json!([{
            "name": "daily_trend",
            "data_roles": {
                "value": "measure:total_amount",
                "category": "entity:sales.order_date"
            },
            "forecast": {
                "time_field": "order_date",
                "period": "day",
                "ignore_last": 0
            },
            "query": {
                "from_datasource": "sales",
                "select": [],
                "group_by": [{
                    "kind": "field_ref",
                    "value": ["null", null],
                    "name": "order_date",
                    "entity": "",
                    "op": "",
                    "children": []
                }],
                "filters": []
            }
        }]);
        let response: Value =
            serde_json::from_slice(&run(&pending_case_request(visuals, json!([])))).unwrap();
        assert_eq!(response["status"], "ok");
        assert_eq!(
            response["result"]["queries"][0]["dax"],
            "EVALUATE VAR __g0_periods = DISTINCT(SELECTCOLUMNS('sales', \"__g0_period\", DATE(YEAR('sales'[order_date]), MONTH('sales'[order_date]), DAY('sales'[order_date])))) RETURN SELECTCOLUMNS(ADDCOLUMNS(__g0_periods, \"__g0_value\", VAR __g0_start = [__g0_period] RETURN CALCULATE([total_amount], FILTER(ALL('sales'[order_date]), 'sales'[order_date] >= __g0_start && 'sales'[order_date] < (__g0_start + 1)))), \"order_date\", [__g0_period], \"value\", [__g0_value])"
        );
    }

    #[test]
    fn multibyte_and_ascii_whitespace_only_annotations_reject_without_panic() {
        for rhs in ["\u{a0}", "\u{a0}\u{3000}", "   "] {
            let tmdl = format!(
                "table sales\n\tcolumn c1\n\t\tannotation PBI_Bridge_CaseOriginal ={rhs}\n"
            );
            let response: Value =
                serde_json::from_slice(&run(&pending_case_request(json!([]), json!([tmdl]))))
                    .unwrap();
            assert_eq!(response["status"], "rejected");
            assert_eq!(response["reason"], "invalid_case_surrogate_annotation");
        }

        let empty_rhs = "table sales\n\tcolumn c1\n\t\tannotation PBI_Bridge_CaseOriginal =\n";
        let response: Value =
            serde_json::from_slice(&run(&pending_case_request(json!([]), json!([empty_rhs]))))
                .unwrap();
        assert_eq!(response["status"], "ok");
    }
}
