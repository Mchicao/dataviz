use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use super::Native;
use dataviz_dax_lowering::dax_lowering::{self as dax, BATCH_DEADLINE};
use dataviz_service_core::{ServiceError, ServiceResult};
use dataviz_service_migration::ports::{DaxBatch, DaxLowering};
use dataviz_service_migration::pyjson::python_repr;
use serde_json::{Map, Value, json};

const CONTEXT_PROTOCOL: &str = "dataviz.dax_context.v1";
const MAX_MODEL_ENTRIES: usize = 8192;
const MAX_BATCH_NODES: usize = 65_536;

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
        derive_columns(&mut semantic_model, culture);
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
                    "measure {}: its DAX formula could not be converted, so visuals that use it show no data",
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

pub(super) fn linked_calendars(model: &Value) -> Vec<Value> {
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

fn is_unread(expression: &Value) -> bool {
    expression["kind"] == "opaque" && expression["name"] == "dax"
}

fn readable_fields(model: &Value) -> BTreeSet<(&str, &str, &str)> {
    items(model, "entities")
        .iter()
        .flat_map(|entity| {
            items(entity, "fields")
                .iter()
                .filter(|field| field["expression"]["kind"] != "opaque")
                .filter_map(|field| {
                    Some((
                        entity["name"].as_str()?,
                        field["name"].as_str()?,
                        field["data_type"].as_str().unwrap_or("unknown"),
                    ))
                })
        })
        .collect()
}

fn derive_columns(model: &mut Value, culture: Option<&str>) {
    let mut places = Vec::new();
    let mut columns = Vec::new();
    for (table, entity) in items(model, "entities").iter().enumerate() {
        for (place, field) in items(entity, "fields").iter().enumerate() {
            if is_unread(&field["expression"]) {
                places.push((table, place));
                columns.push(json!({
                    "entity": entity["name"],
                    "name": field["name"],
                    "text": field["expression"]["value"],
                }));
            }
        }
    }
    if columns.is_empty() {
        return;
    }
    let mut request = json!({
        "protocol": CONTEXT_PROTOCOL,
        "expressions": [],
        "measures": [],
        "fields": readable_fields(model),
        "columns": columns,
    });
    if let Some(culture) = culture {
        request["culture"] = culture.into();
    }
    let Ok(mut response) = compile_json(&request) else {
        tracing::warn!(columns = places.len(), "dax_columns_unread");
        return;
    };
    let found = response["columns"].as_array_mut();
    for ((table, place), found) in places.into_iter().zip(found.into_iter().flatten()) {
        if found.is_null() {
            continue;
        }
        let field = &mut model["entities"][table]["fields"][place];
        field["expression"] = found[0].take();
        if field["data_type"]
            .as_str()
            .is_none_or(|kind| kind == "unknown")
            && !found[1].is_null()
        {
            field["data_type"] = found[1].take();
        }
    }
}

fn lowered_measures(model: &Value, culture: Option<&str>) -> BTreeMap<String, Value> {
    let metrics = items(model, "metrics");
    let pending: Vec<_> = metrics
        .iter()
        .filter(|metric| is_unread(&metric["expression"]))
        .collect();
    if pending.is_empty() {
        return BTreeMap::new();
    }
    let typed = readable_fields(model);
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
        links: items(model, "relationships"),
        costs: BTreeMap::new(),
    };
    candidates
        .into_iter()
        .filter(|(name, _)| check.cost(name).is_some())
        .map(|(name, expression)| (name.to_owned(), expression.clone()))
        .collect()
}

fn lowered_expressions(request: Value, count: usize) -> Vec<Value> {
    lower_context_until(request, count, Instant::now() + BATCH_DEADLINE)
}

fn lower_context_until(mut request: Value, count: usize, deadline: Instant) -> Vec<Value> {
    if items(&request, "measures").len() > MAX_MODEL_ENTRIES {
        tracing::warn!(measures = count, lowered = 0, "dax_context_split");
        return vec![Value::Null; count];
    }
    let lower = |request: &Value, count: usize| {
        if Instant::now() >= deadline {
            return None;
        }
        let input = serde_json::to_vec(request).ok()?;
        let raw = dax::compile_context_until(&input, deadline)?;
        let mut response: Value = serde_json::from_slice(&raw).ok()?;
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
        .take_while(|_| Instant::now() < deadline)
        .map(|expression| {
            request["expressions"] = json!([expression]);
            lower(&request, 1)
                .and_then(|mut results| results.pop())
                .unwrap_or_default()
        })
        .chain(std::iter::repeat_n(Value::Null, count))
        .take(count)
        .collect();
    tracing::warn!(
        measures = count,
        lowered = results.iter().filter(|result| result.is_object()).count(),
        "dax_context_split"
    );
    results
}

struct CostFrame<'a> {
    name: &'a str,
    owner: &'a str,
    count: usize,
    depth: usize,
    pending: Vec<&'a Value>,
}

struct ContextCheck<'a> {
    measures: BTreeMap<&'a str, (&'a str, &'a Value)>,
    fields: BTreeSet<(&'a str, &'a str)>,
    links: &'a [Value],
    costs: BTreeMap<&'a str, Option<(usize, usize)>>,
}

impl<'a> ContextCheck<'a> {
    fn fail_frames(&mut self, mut stack: Vec<CostFrame<'a>>) -> Option<(usize, usize)> {
        for frame in stack.drain(..) {
            self.costs.insert(frame.name, None);
        }
        None
    }

    fn cost(&mut self, root_name: &'a str) -> Option<(usize, usize)> {
        if let Some(&cost) = self.costs.get(root_name) {
            return cost;
        }
        let Some(&(owner, root)) = self.measures.get(root_name) else {
            self.costs.insert(root_name, None);
            return None;
        };
        let mut stack = vec![CostFrame {
            name: root_name,
            owner,
            count: 0,
            depth: 1,
            pending: vec![root],
        }];
        let mut active = BTreeSet::from([root_name]);
        loop {
            let next_node = stack.last_mut().and_then(|frame| frame.pending.pop());
            let Some(node) = next_node else {
                let done = stack.pop()?;
                active.remove(done.name);
                let result = Some((done.count, done.depth));
                self.costs.insert(done.name, result);
                let Some(parent) = stack.last_mut() else {
                    return result;
                };
                parent.count += done.count;
                parent.depth = parent.depth.max(done.depth + 1);
                if parent.count > MAX_CONTEXT_VISITS || parent.depth > MAX_CONTEXT_DEPTH {
                    return self.fail_frames(stack);
                }
                continue;
            };
            let owner = stack.last().map_or("", |frame| frame.owner);
            let children = items(node, "children");
            let node_name = node["name"].as_str().unwrap_or_default();
            let mut failed = false;
            let mut callee: Option<(&'a str, &'a str, &'a Value)> = None;
            let mut added_cost: Option<(usize, usize)> = None;
            match node["kind"].as_str() {
                None | Some("opaque") => failed = true,
                Some("field_ref") => {
                    let entity = node["entity"]
                        .as_str()
                        .filter(|entity| !entity.is_empty())
                        .unwrap_or(owner);
                    if !self.fields.contains(&(entity, node_name)) {
                        failed = true;
                    }
                }
                Some("modify") if !self.modifies(node, node_name, children) => failed = true,
                Some("measure_ref") => {
                    if let Some(&known) = self.costs.get(node_name) {
                        match known {
                            Some(pair) => added_cost = Some(pair),
                            None => failed = true,
                        }
                    } else if active.contains(node_name) {
                        failed = true;
                    } else if let Some(&(callee_owner, callee_root)) = self.measures.get(node_name)
                    {
                        callee = Some((node_name, callee_owner, callee_root));
                    } else {
                        failed = true;
                    }
                }
                _ => (),
            }
            let frame = stack.last_mut()?;
            frame.count += 1;
            if let Some((size, height)) = added_cost {
                frame.count += size;
                frame.depth = frame.depth.max(height + 1);
            }
            if failed || frame.count > MAX_CONTEXT_VISITS || frame.depth > MAX_CONTEXT_DEPTH {
                return self.fail_frames(stack);
            }
            frame.pending.extend(children);
            if let Some((callee_name, callee_owner, callee_root)) = callee {
                active.insert(callee_name);
                stack.push(CostFrame {
                    name: callee_name,
                    owner: callee_owner,
                    count: 0,
                    depth: 1,
                    pending: vec![callee_root],
                });
            }
        }
    }

    fn keyed(&self, entity: &str) -> bool {
        let alone = |link: &Value, key: &str| items(link, key).len() == 1;
        self.links
            .iter()
            .filter(|link| link["active"] == true)
            .any(|link| {
                let one = link["cardinality"] == "one_to_one";
                link["to_entity"] == entity
                    && alone(link, "to_fields")
                    && (one || link["cardinality"] == "many_to_one")
                    || link["from_entity"] == entity
                        && alone(link, "from_fields")
                        && (one || link["cardinality"] == "one_to_many")
            })
    }

    fn modifies(&self, node: &Value, name: &str, children: &[Value]) -> bool {
        match name {
            "year_to_date" | "replace_filter" | "selected_value" | "multiple_round"
            | "add_filter" | "selected_filter" | "avg_values" | "sum_values" | "min_values"
            | "max_values" | "filter_values" => children.len() == 2,
            "reset_filter" if children.len() == 2 => true,
            "reset_filter" => {
                (node["op"] == "except" || node["op"] == "calendar") && children.len() > 2
            }
            "among_values" => matches!(children.len(), 1 | 2),
            "table_rows" => {
                children.is_empty() && node["entity"].as_str().is_some_and(|name| self.keyed(name))
            }
            "in_scope" | "all_selected" | "is_filtered" | "is_cross_filtered" | "row_value"
            | "outer_context" | "descending" | "unavailable" => children.len() == 1,
            "table_values" | "total" | "largest" | "smallest" | "mean" => !children.is_empty(),
            "rank_values" | "fixed_text" | "use_relationship" => children.len() == 3,
            "restore_filter" | "rank_listed" => children.len() >= 2,
            "join_values" | "top_values" => children.len() >= 3,
            "remove_filter" => !children.is_empty(),
            "prior_in_partition" => children.len() == 3,
            "average_rows" if node["entity"].as_str().is_some_and(|name| self.keyed(name)) => {
                children.len() == 1
            }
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
            lower_context_until(request(1), 1, Instant::now()),
            [Value::Null]
        );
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
                "measure '{name}': its DAX formula could not be converted, so visuals that use it show no data"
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
    fn measure_lowering_is_order_independent_and_bounded_on_deep_and_branching_chains() {
        let opaque = |name: String, text: String| {
            json!({"name":name,"entity":"Sales",
                "expression":{"kind":"opaque","name":"dax","value":text,"children":[]}})
        };
        let chain = |prefix: &str, ascending: bool| {
            let mut metrics = Vec::new();
            for i in 0..35 {
                let name = if ascending {
                    format!("{prefix}{i:02}")
                } else {
                    format!("{prefix}{:02}", 34 - i)
                };
                let text = if i == 34 {
                    "SUM(Sales[Amount])".to_owned()
                } else {
                    let next = if ascending {
                        format!("{prefix}{:02}", i + 1)
                    } else {
                        format!("{prefix}{:02}", 33 - i)
                    };
                    format!("[{next}]")
                };
                metrics.push(opaque(name, text));
            }
            let model = json!({
                "entities":[{"name":"Sales","fields":[{"name":"Amount","expression":null}]}],
                "metrics": metrics,
            });
            let (lowered, _) = Native.lower_context(model, Vec::new(), None).unwrap();
            items(&lowered, "metrics")
                .iter()
                .map(|metric| metric["expression"]["kind"] != "opaque")
                .collect::<Vec<_>>()
        };
        let forward = chain("M", true);
        let reverse = chain("A", false);
        assert_eq!(forward, reverse);
        assert!(forward[..3].iter().all(|kept| !kept));
        assert!(forward[3..].iter().all(|kept| *kept));

        let mut diamond = Vec::new();
        for i in 0..25 {
            let next = format!("B{:02}", i + 1);
            diamond.push(opaque(format!("B{i:02}"), format!("[{next}] + [{next}]")));
        }
        diamond.push(opaque("B25".to_owned(), "[C00] + 1".to_owned()));
        for i in 0..35 {
            let text = if i == 34 {
                "SUM(Sales[Amount])".to_owned()
            } else {
                format!("[C{:02}]", i + 1)
            };
            diamond.push(opaque(format!("C{i:02}"), text));
        }
        diamond.push(opaque("CycleA".to_owned(), "[CycleB] + 1".to_owned()));
        diamond.push(opaque("CycleB".to_owned(), "[CycleA] + 1".to_owned()));
        let model = json!({
            "entities":[{"name":"Sales","fields":[{"name":"Amount","expression":null}]}],
            "metrics": diamond,
        });
        let (lowered, _) = Native.lower_context(model, Vec::new(), None).unwrap();
        let kept: Vec<_> = items(&lowered, "metrics")
            .iter()
            .map(|metric| metric["expression"]["kind"] != "opaque")
            .collect();
        assert!(kept[..29].iter().all(|ok| !ok));
        assert!(kept[29..61].iter().all(|ok| *ok));
        assert_eq!(&kept[61..], &[false, false]);
    }

    #[test]
    fn calculated_columns_without_stored_values_are_read_by_measures() {
        let opaque = |text: &str| json!({"kind":"opaque","name":"dax","value":text,"children":[]});
        let model = json!({
            "entities":[{"name":"Sales","fields":[
                {"name":"Day","data_type":"date","expression":null},
                {"name":"Label","data_type":"string","expression":opaque("\"H\" & [Half]")},
                {"name":"Half","data_type":"unknown","expression":opaque("IF(MONTH([Day]) > 6, 2, 1)")},
                {"name":"Rank","data_type":"unknown","expression":opaque("RANKX(Sales, [Day])")}]}],
            "metrics":[
                {"name":"Halves","entity":"Sales","expression":opaque("SUM(Sales[Half])")},
                {"name":"Ranks","entity":"Sales","expression":opaque("SUM(Sales[Rank])")}],
        });
        let (lowered, _) = Native.lower_context(model, Vec::new(), None).unwrap();
        let fields = items(&lowered["entities"][0], "fields");
        assert_eq!(fields[1]["expression"]["op"], "concat");
        assert_eq!(fields[2]["expression"]["kind"], "conditional");
        assert_eq!(fields[2]["data_type"], "integer");
        assert_eq!(fields[3]["expression"]["kind"], "opaque");
        let metrics = items(&lowered, "metrics");
        assert_eq!(metrics[0]["expression"]["kind"], "agg");
        assert_eq!(metrics[1]["expression"]["kind"], "opaque");
    }

    #[test]
    fn rows_of_a_table_are_read_only_through_its_relationship_key() {
        let measure = |name: &str, text: &str| {
            json!({"name":name,"entity":"Sales",
                "expression":{"kind":"opaque","name":"dax","value":text,"children":[]}})
        };
        let field = |name: &str| json!({"name":name,"data_type":"integer"});
        let mut model = json!({
            "entities":[
                {"name":"Sales","fields":[field("Item"), field("Amount")]},
                {"name":"Product","fields":[field("Item"), field("Size")]}],
            "metrics":[
                measure("Total", "SUM(Sales[Amount])"),
                measure("Rank", "RANKX(ALL('Product'), [Total])"),
                measure("Rows", "COUNTROWS(FILTER(Sales, [Total] > 3))")],
            "relationships":[{"from_entity":"Sales","from_fields":["Item"],"to_entity":"Product",
                "to_fields":["Item"],"cardinality":"many_to_one","active":true}]});
        let lowered = |model: &Value| {
            lowered_measures(model, None)
                .into_keys()
                .collect::<Vec<_>>()
        };
        assert_eq!(lowered(&model), ["Rank", "Total"]);
        model["relationships"][0]["active"] = json!(false);
        assert_eq!(lowered(&model), ["Total"]);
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
            (Some("es-ES"), "binary"),
            (Some("ja-JP"), "opaque"),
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
