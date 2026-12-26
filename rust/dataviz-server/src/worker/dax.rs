use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use super::Native;
use dataviz_dax_lowering::dax_lowering as dax;
use dataviz_service_core::{ServiceError, ServiceResult};
use dataviz_service_migration::ports::{DaxBatch, DaxLowering};
use dataviz_service_migration::pyjson::python_repr;
use serde_json::{Map, Value, json};

const CONTEXT_PROTOCOL: &str = "dataviz.dax_context.v1";
const MAX_MODEL_ENTRIES: usize = 8192;
const MAX_BATCH_NODES: usize = 65_536;
const BATCH_DEADLINE: Duration = Duration::from_secs(20);

fn collect_tables(
    text: &str,
    folds: &mut BTreeMap<String, String>,
    digits: &mut BTreeMap<String, String>,
) {
    for ch in text.chars() {
        if !ch.is_ascii() {
            let folded: String = ch.to_lowercase().collect();
            if folded.chars().count() <= 3 {
                folds.entry(ch.to_string()).or_insert(folded);
            }
            if let Some(d) = ch.to_digit(10) {
                digits
                    .entry(ch.to_string())
                    .or_insert_with(|| d.to_string());
            }
        }
    }
}

fn compile_json(request: &Value) -> ServiceResult<Value> {
    let encoded = serde_json::to_vec(request).map_err(ServiceError::internal)?;
    let raw = dax::respond(&encoded);
    let response: Value = serde_json::from_slice(&raw).map_err(ServiceError::internal)?;
    if response.get("error").is_some() {
        return Err(ServiceError::bad_request(
            "DAX lowering rejected the request.",
        ));
    }
    Ok(response)
}

fn lower_within(
    request: &mut Value,
    formulas: &[String],
    deadline: Instant,
    lowered: &mut Vec<Option<Value>>,
) -> ServiceResult<()> {
    let end = lowered.len() + formulas.len();
    if Instant::now() < deadline {
        request["expressions"] = json!(formulas);
        match compile_json(request) {
            Ok(mut response) => {
                let results = response["results"].as_array_mut();
                lowered.extend(results.into_iter().flatten().map(|item| {
                    if item["status"] == "ok" {
                        item.get_mut("expression").map(Value::take)
                    } else {
                        None
                    }
                }));
            }
            Err(error) if error.status != 400 => return Err(error),
            Err(_) if formulas.len() > 1 => {
                let (left, right) = formulas.split_at(formulas.len() / 2);
                lower_within(request, left, deadline, lowered)?;
                lower_within(request, right, deadline, lowered)?;
            }
            Err(_) => (),
        }
    }
    lowered.resize(end, None);
    Ok(())
}

fn node_count(expression: &Value) -> usize {
    1 + items(expression, "children")
        .iter()
        .map(node_count)
        .sum::<usize>()
}

fn within_node_budget(lowered: &mut [Option<Value>]) {
    let mut room = MAX_BATCH_NODES;
    for slot in lowered {
        if let Some(expression) = slot {
            match room.checked_sub(node_count(expression)) {
                Some(left) => room = left,
                None => *slot = None,
            }
        }
    }
}

impl DaxLowering for Native {
    fn compile_batch(&self, batch: &DaxBatch) -> ServiceResult<Vec<Option<Value>>> {
        if batch.formulas.is_empty() {
            return Ok(Vec::new());
        }
        if batch.measures.len() > MAX_MODEL_ENTRIES || batch.references.len() > MAX_MODEL_ENTRIES {
            return Ok(vec![None; batch.formulas.len()]);
        }
        let mut folds = BTreeMap::new();
        let mut digits = BTreeMap::new();
        for formula in &batch.formulas {
            collect_tables(formula, &mut folds, &mut digits);
        }
        let mut measures = Map::new();
        for (key, value) in &batch.measures {
            collect_tables(key, &mut folds, &mut digits);
            collect_tables(value, &mut folds, &mut digits);
            measures.insert(key.clone(), Value::String(value.clone()));
        }
        let mut references = Vec::with_capacity(batch.references.len());
        for reference in &batch.references {
            collect_tables(&reference.table_key, &mut folds, &mut digits);
            collect_tables(&reference.name_key, &mut folds, &mut digits);
            collect_tables(&reference.entity, &mut folds, &mut digits);
            collect_tables(&reference.name, &mut folds, &mut digits);
            references.push(json!([
                reference.table_key,
                reference.name_key,
                {
                    "kind": reference.kind,
                    "entity": reference.entity,
                    "name": reference.name,
                    "data_type": reference.data_type.unwrap_or("unknown"),
                    "value": Value::Null,
                    "op": "",
                    "children": [],
                    "distinct": false
                }
            ]));
        }
        let mut request = json!({
            "protocol": dax::PROTOCOL,
            "expressions": [],
            "measures": measures,
            "references": references,
            "case_folds": folds,
            "decimal_digits": digits,
        });
        let mut lowered = Vec::with_capacity(batch.formulas.len());
        let deadline = Instant::now() + BATCH_DEADLINE;
        lower_within(&mut request, &batch.formulas, deadline, &mut lowered)?;
        within_node_budget(&mut lowered);
        Ok(lowered)
    }

    fn lower_context(
        &self,
        mut semantic_model: Value,
        notes: Vec<String>,
        culture: Option<&str>,
    ) -> ServiceResult<(Value, Vec<String>)> {
        let lowered = lowered_measures(&semantic_model, culture);
        if lowered.is_empty() {
            return Ok((semantic_model, notes));
        }
        for metric in semantic_model["metrics"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            if let Some(expression) = metric["name"].as_str().and_then(|name| lowered.get(name)) {
                metric["expression"] = expression.clone();
            }
        }
        let resolved: BTreeSet<String> = lowered
            .keys()
            .map(|name| {
                format!(
                    "measure {}: DAX not representable in neutral grammar; preserved as opaque DAX",
                    python_repr(name)
                )
            })
            .collect();
        let notes = notes
            .into_iter()
            .filter(|note| !resolved.contains(note))
            .collect();
        Ok((semantic_model, notes))
    }
}

const AUTO_DATE_TABLE: &str = "LocalDateTable_";
const MAX_CONTEXT_DEPTH: usize = 32;
const MAX_CONTEXT_VISITS: usize = 8192;
const MAX_DESCRIBED_BYTES: usize = 2 * 1024 * 1024;

fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

fn described(metrics: &[Value]) -> Vec<Value> {
    let mut room = MAX_DESCRIBED_BYTES;
    metrics
        .iter()
        .map(|metric| {
            let (name, expression) = (&metric["name"], &metric["expression"]);
            let size = if expression["kind"] == "opaque" {
                None
            } else {
                serde_json::to_vec(expression).ok().map(|text| text.len())
            };
            match size.and_then(|size| room.checked_sub(size)) {
                Some(left) => {
                    room = left;
                    json!([name, metric["entity"], expression])
                }
                None => name.clone(),
            }
        })
        .collect()
}

fn linked_calendars(model: &Value) -> Vec<Value> {
    let mut found: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
    for link in items(model, "relationships") {
        if link["active"] != true
            || link["cardinality"] != "many_to_one"
            || link["to_fields"] != json!(["Date"])
        {
            continue;
        }
        if let ([field], Some(table), Some(calendar)) = (
            items(link, "from_fields"),
            link["from_entity"].as_str(),
            link["to_entity"].as_str(),
        ) && let Some(field) = field.as_str()
            && calendar.starts_with(AUTO_DATE_TABLE)
        {
            found.entry((table, field)).or_default().push(calendar);
        }
    }
    found
        .into_iter()
        .filter(|(_, calendars)| calendars.len() == 1)
        .map(|((table, field), calendars)| json!([table, field, calendars[0]]))
        .collect()
}

fn lowered_measures(model: &Value, culture: Option<&str>) -> BTreeMap<String, Value> {
    let metrics = items(model, "metrics");
    let pending: Vec<_> = metrics
        .iter()
        .filter(|metric| {
            metric["expression"]["kind"] == "opaque" && metric["expression"]["name"] == "dax"
        })
        .collect();
    if pending.is_empty() {
        return BTreeMap::new();
    }
    let typed: BTreeSet<(&str, &str, &str)> = items(model, "entities")
        .iter()
        .flat_map(|entity| {
            items(entity, "fields")
                .iter()
                .filter(|field| field["expression"].is_null())
                .filter_map(|field| {
                    Some((
                        entity["name"].as_str()?,
                        field["name"].as_str()?,
                        field["data_type"].as_str().unwrap_or("unknown"),
                    ))
                })
        })
        .collect();
    let mut request = json!({
        "protocol": CONTEXT_PROTOCOL,
        "expressions": pending
            .iter()
            .map(|metric| json!({
                "entity": metric["entity"],
                "name": metric["name"],
                "text": metric["expression"]["value"],
            }))
            .collect::<Vec<_>>(),
        "measures": described(metrics),
        "fields": typed,
    });
    if let Some(culture) = culture {
        request["culture"] = culture.into();
    }
    let calendars = linked_calendars(model);
    if !calendars.is_empty() {
        request["calendars"] = calendars.into();
    }
    let results = lowered_expressions(request, pending.len());
    let candidates: BTreeMap<&str, &Value> = pending
        .iter()
        .zip(&results)
        .filter(|(_, expression)| expression.is_object())
        .filter_map(|(metric, expression)| Some((metric["name"].as_str()?, expression)))
        .collect();
    let mut check = ContextCheck {
        measures: metrics
            .iter()
            .filter_map(|metric| {
                let name = metric["name"].as_str()?;
                let expression = candidates.get(name).copied();
                Some((
                    name,
                    (
                        metric["entity"].as_str().unwrap_or_default(),
                        expression.unwrap_or(&metric["expression"]),
                    ),
                ))
            })
            .collect(),
        fields: typed
            .iter()
            .map(|(entity, name, _)| (*entity, *name))
            .collect(),
        costs: BTreeMap::new(),
    };
    candidates
        .into_iter()
        .filter(|(name, _)| check.cost(name, &mut Vec::new()).is_some())
        .map(|(name, expression)| (name.to_owned(), expression.clone()))
        .collect()
}

fn lowered_expressions(mut request: Value, count: usize) -> Vec<Value> {
    if items(&request, "measures").len() > MAX_MODEL_ENTRIES {
        tracing::warn!(measures = count, lowered = 0, "dax_context_split");
        return vec![Value::Null; count];
    }
    let lower = |request: &Value, count: usize| {
        let mut response = compile_json(request).ok()?;
        match response["results"].take() {
            Value::Array(results) if results.len() == count => Some(results),
            _ => None,
        }
    };
    if let Some(results) = lower(&request, count) {
        return results;
    }
    let expressions = request["expressions"].take();
    let results: Vec<Value> = expressions
        .as_array()
        .into_iter()
        .flatten()
        .map(|expression| {
            request["expressions"] = json!([expression]);
            lower(&request, 1)
                .and_then(|mut results| results.pop())
                .unwrap_or_default()
        })
        .collect();
    tracing::warn!(
        measures = count,
        lowered = results.iter().filter(|result| result.is_object()).count(),
        "dax_context_split"
    );
    results
}

struct ContextCheck<'a> {
    measures: BTreeMap<&'a str, (&'a str, &'a Value)>,
    fields: BTreeSet<(&'a str, &'a str)>,
    costs: BTreeMap<&'a str, Option<(usize, usize)>>,
}

impl<'a> ContextCheck<'a> {
    fn cost(&mut self, name: &'a str, visiting: &mut Vec<&'a str>) -> Option<(usize, usize)> {
        if visiting.contains(&name) || visiting.len() >= MAX_CONTEXT_DEPTH {
            return None;
        }
        if let Some(cost) = self.costs.get(name) {
            return *cost;
        }
        visiting.push(name);
        let cost = self.measured(name, visiting);
        visiting.pop();
        self.costs.insert(name, cost);
        cost
    }

    fn measured(&mut self, name: &'a str, visiting: &mut Vec<&'a str>) -> Option<(usize, usize)> {
        let (owner, root) = *self.measures.get(name)?;
        let (mut count, mut depth) = (0, 1);
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            count += 1;
            let children = items(node, "children");
            let node_name = node["name"].as_str().unwrap_or_default();
            match node["kind"].as_str()? {
                "opaque" => return None,
                "field_ref" => {
                    let entity = node["entity"]
                        .as_str()
                        .filter(|entity| !entity.is_empty())
                        .unwrap_or(owner);
                    if !self.fields.contains(&(entity, node_name)) {
                        return None;
                    }
                }
                "modify" if !self.modifies(node, node_name, children) => return None,
                "measure_ref" => {
                    let (size, height) = self.cost(node_name, visiting)?;
                    count += size;
                    depth = depth.max(height + 1);
                }
                _ => (),
            }
            if count > MAX_CONTEXT_VISITS || depth > MAX_CONTEXT_DEPTH {
                return None;
            }
            pending.extend(children);
        }
        Some((count, depth))
    }

    fn modifies(&self, node: &Value, name: &str, children: &[Value]) -> bool {
        match name {
            "year_to_date" | "replace_filter" | "selected_value" | "multiple_round"
            | "add_filter" | "reset_filter" | "selected_filter" | "avg_values" | "sum_values"
            | "min_values" | "max_values" | "filter_values" => children.len() == 2,
            "in_scope" | "all_selected" | "is_filtered" | "is_cross_filtered" | "row_value"
            | "outer_context" | "descending" | "unavailable" => children.len() == 1,
            "table_values" | "total" | "largest" | "smallest" | "mean" => !children.is_empty(),
            "rank_values" | "fixed_text" => children.len() == 3,
            "restore_filter" | "rank_listed" => children.len() >= 2,
            "join_values" | "top_values" => children.len() >= 3,
            "remove_filter" => !children.is_empty(),
            "prior_in_partition" => children.len() == 3,
            "average_rows" => children.first().is_some_and(|metric| {
                metric["kind"] == "measure_ref"
                    && children.len() == 1
                    && metric["name"]
                        .as_str()
                        .and_then(|name| self.measures.get(name))
                        .is_some_and(|(owner, body)| {
                            body["kind"] == "agg"
                                && matches!(
                                    body["name"].as_str(),
                                    Some("sum" | "min" | "max" | "avg")
                                )
                                && body["children"][0]["kind"] == "field_ref"
                                && reads_only(body, node["entity"].as_str(), owner)
                        })
            }),
            _ => false,
        }
    }
}

fn reads_only(node: &Value, entity: Option<&str>, owner: &str) -> bool {
    let own = node["entity"]
        .as_str()
        .filter(|name| !name.is_empty())
        .unwrap_or(owner);
    (node["kind"] != "field_ref" || Some(own) == entity)
        && items(node, "children")
            .iter()
            .all(|child| reads_only(child, entity, owner))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dataviz_service_migration::ports::QualifiedReference;

    fn columns(count: usize) -> Vec<QualifiedReference> {
        (0..count)
            .map(|index| QualifiedReference {
                table_key: "sales".into(),
                name_key: format!("c{index}"),
                kind: "field_ref",
                entity: "Sales".into(),
                name: format!("C{index}"),
                data_type: None,
            })
            .collect()
    }

    fn batch(formulas: Vec<String>, references: usize) -> DaxBatch {
        DaxBatch {
            formulas,
            measures: Vec::new(),
            references: columns(references),
        }
    }

    #[test]
    fn a_model_past_the_entry_limit_keeps_its_formulas_opaque() {
        let formulas = vec!["SUM(Sales[C0])".to_owned(), "1 + 1".to_owned()];
        let full = Native
            .compile_batch(&batch(formulas.clone(), MAX_MODEL_ENTRIES))
            .unwrap();
        assert!(full.iter().all(Option::is_some));
        let over = Native
            .compile_batch(&batch(formulas.clone(), MAX_MODEL_ENTRIES + 1))
            .unwrap();
        assert_eq!(over, [None, None]);
        let named = DaxBatch {
            formulas,
            measures: (0..=MAX_MODEL_ENTRIES)
                .map(|index| (format!("m{index}"), format!("M{index}")))
                .collect(),
            references: columns(1),
        };
        assert_eq!(Native.compile_batch(&named).unwrap(), [None, None]);
    }

    #[test]
    fn a_context_past_the_entry_limit_is_not_lowered() {
        let request = |count: usize| {
            let names: Vec<_> = (0..count).map(|index| format!("M{index}")).collect();
            json!({"protocol":CONTEXT_PROTOCOL,"measures":names,"fields":[["Sales","Amount"]],
                "expressions":[{"entity":"Sales","name":"M0","text":"SUM(Sales[Amount])"}]})
        };
        assert!(lowered_expressions(request(MAX_MODEL_ENTRIES), 1)[0].is_object());
        assert_eq!(
            lowered_expressions(request(MAX_MODEL_ENTRIES + 1), 1),
            [Value::Null]
        );
    }

    #[test]
    fn a_split_batch_stays_within_the_node_budget() {
        const NODES: usize = 119;
        let mut formulas = vec![vec!["1"; 60].join("+"); 600];
        formulas.push("1".into());
        let lowered = Native.compile_batch(&batch(formulas, 0)).unwrap();
        let fitting = MAX_BATCH_NODES / NODES;
        assert_eq!(lowered.len(), 601);
        assert_eq!(node_count(lowered[0].as_ref().unwrap()), NODES);
        assert!(lowered[..fitting].iter().all(Option::is_some));
        assert!(lowered[fitting..600].iter().all(Option::is_none));
        assert!(lowered[600].is_some());
        assert!(lowered.iter().flatten().map(node_count).sum::<usize>() <= MAX_BATCH_NODES);
    }

    #[test]
    fn a_rejected_formula_leaves_its_siblings_lowered() {
        let formulas = vec![
            "SUM(Sales[C0])".to_owned(),
            " ".repeat(dax::INPUT_BYTES + 1),
            "UNKNOWN(1)".to_owned(),
            "MAX(Sales[C0])".to_owned(),
        ];
        let lowered = Native.compile_batch(&batch(formulas, 1)).unwrap();
        let names: Vec<_> = lowered
            .iter()
            .map(|slot| slot.as_ref().and_then(|found| found["name"].as_str()))
            .collect();
        assert_eq!(names, [Some("sum"), None, None, Some("max")]);
    }

    #[test]
    fn a_batch_past_its_deadline_is_not_lowered() {
        let mut request = json!({"protocol":dax::PROTOCOL,"expressions":[],"measures":{},
            "references":[],"case_folds":{},"decimal_digits":{}});
        let formulas = ["1".to_owned(), "2".to_owned()];
        let mut lowered = Vec::new();
        lower_within(&mut request, &formulas, Instant::now(), &mut lowered).unwrap();
        assert_eq!(lowered, [None, None]);
    }

    #[test]
    fn opaque_measures_are_replaced_only_when_every_dependency_is_known() {
        let opaque = |name: &str, text: &str| {
            json!({"name":name,"entity":"Sales",
                "expression":{"kind":"opaque","name":"dax","value":text,"children":[]}})
        };
        let model = json!({
        "entities":[{"name":"Sales","fields":[
            {"name":"Kind","expression":null,"data_type":"string"},
            {"name":"Amount","expression":null}]}],
        "metrics":[
            opaque("Total", "SUM(Sales[Amount])"),
            opaque("Some", "CALCULATE([Total], FILTER(Sales, Sales[Kind] IN {\"a\", \"b\"}))"),
            opaque("Broken", "UNKNOWN(Sales[Amount])"),
            opaque("Dependent", "[Broken] + 1"),
            {"name":"Label","entity":"Sales","expression":{"kind":"agg","name":"max","children":[
                {"kind":"field_ref","entity":"Sales","name":"Kind","children":[]}]}},
            opaque("Shown", "\"Kind: \" & [Label]"),
            opaque("Again", "[Shown] & \"!\""),
        ]});
        let note = |name: &str| {
            format!(
                "measure '{name}': DAX not representable in neutral grammar; preserved as opaque DAX"
            )
        };
        let (lowered, notes) = Native
            .lower_context(model, vec![note("Some"), note("Broken")], None)
            .unwrap();
        let kinds: Vec<_> = items(&lowered, "metrics")
            .iter()
            .map(|metric| metric["expression"]["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "agg", "modify", "opaque", "opaque", "agg", "binary", "binary"
            ]
        );
        assert_eq!(notes, [note("Broken")]);
    }

    #[test]
    fn a_date_column_names_its_only_hidden_calendar() {
        let link = |field: &str, calendar: &str, active: bool| {
            json!({"from_entity":"Sales","from_fields":[field],"to_entity":calendar,
                "to_fields":["Date"],"active":active,"cardinality":"many_to_one"})
        };
        let model = json!({"relationships":[
            link("Ordered", "LocalDateTable_a", true), link("Shipped", "LocalDateTable_b", false),
            link("Paid", "Calendar", true), link("Due", "LocalDateTable_c", true),
            link("Due", "LocalDateTable_d", true)]});
        assert_eq!(
            linked_calendars(&model),
            [json!(["Sales", "Ordered", "LocalDateTable_a"])]
        );
        assert!(linked_calendars(&json!({})).is_empty());
    }

    #[test]
    fn month_names_follow_the_culture_of_the_model() {
        let measure = |name: &str, text: &str| {
            json!({"name":name,"entity":"Dates",
                "expression":{"kind":"opaque","name":"dax","value":text,"children":[]}})
        };
        let model = json!({
            "entities":[{"name":"Dates","fields":[
                {"name":"Date","expression":null,"data_type":"datetime"}]}],
            "metrics":[
                measure("Today", "DATE(2014, 1, 28)"),
                measure("Last Full Month",
                    "\"Last Full Month: \" & FORMAT(EOMONTH([Today], -1), \"yyyy-mmm\")")]
        });
        for (culture, kind) in [
            (Some("en-US"), "binary"),
            (Some("es-ES"), "opaque"),
            (None, "opaque"),
        ] {
            let (lowered, _) = Native
                .lower_context(model.clone(), Vec::new(), culture)
                .unwrap();
            assert_eq!(
                lowered["metrics"][1]["expression"]["kind"], kind,
                "{culture:?}"
            );
        }
    }
}
