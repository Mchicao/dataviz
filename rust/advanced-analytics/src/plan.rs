use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::input::Fields;
use crate::{ask, influencers};

const REQUEST: &str = "invalid_analysis_request";
const QUERY: &str = "invalid_analysis_query";
const MAX_PATH: usize = 16;
const MAX_LOOKUPS: usize = 24;
const MAX_MEMBERS: usize = 200;

type Result<T> = std::result::Result<T, &'static str>;

pub fn run(input: &Map<String, Value>) -> Result<Value> {
    let envelope = Fields::new(input, &["operation", "body", "model"])?;
    let body = envelope.required("body")?.as_object().ok_or(REQUEST)?;
    let model = input.get("model");
    match body.get("operation").and_then(Value::as_str) {
        Some("key_influencers") => Observations::parse(body)?.plan(model),
        Some("decomposition") => branches(body),
        Some("ask") => catalog(body, model),
        _ => Err(REQUEST),
    }
}

struct Query<'a> {
    source: &'a str,
    select: &'a [Value],
    groups: &'a [Value],
    filters: &'a [Value],
    selections: &'a [Value],
}

impl<'a> Query<'a> {
    fn parse(body: &Fields<'a>) -> Result<Self> {
        let query = body.required("query").map_err(|_| REQUEST)?;
        Fields::new(
            query.as_object().ok_or(QUERY)?,
            &[
                "from_datasource",
                "select",
                "group_by",
                "filters",
                "selections",
                "parameters",
                "sort_by",
                "limit",
                "offset",
                "omit_blank_rows",
                "blanks_as_zero",
            ],
        )
        .map_err(|_| QUERY)?;
        if !query["limit"].is_null() || !query["offset"].is_null() {
            return Err(QUERY);
        }
        Ok(Self {
            source: query["from_datasource"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(QUERY)?,
            select: query["select"].as_array().ok_or(QUERY)?,
            groups: query["group_by"].as_array().ok_or(QUERY)?,
            filters: query["filters"].as_array().ok_or(QUERY)?,
            selections: query["selections"].as_array().ok_or(QUERY)?,
        })
    }

    fn expression(&self, alias: &str) -> Result<&'a Value> {
        self.select
            .iter()
            .find(|item| !alias.is_empty() && item["alias"] == alias)
            .and_then(|item| item.get("expression"))
            .ok_or(QUERY)
    }
}

fn row_level(expression: &Value) -> bool {
    !matches!(
        expression["kind"].as_str(),
        Some("agg" | "measure_ref" | "lod" | "window")
    ) && expression["children"]
        .as_array()
        .is_some_and(|children| children.iter().all(row_level))
}

fn local(field: &Value, source: &str) -> bool {
    field["entity"] == "" || field["entity"] == source
}

fn physical(model: &Value, source: &str, name: &Value) -> Result<bool> {
    let fields = model.as_array().ok_or("model_unavailable")?;
    Ok(fields.iter().any(|field| {
        field["entity"] == source
            && &field["name"] == name
            && field["calculated"] == false
            && matches!(field["data_type"].as_str(), Some("integer" | "decimal"))
    }))
}

struct Observations<'a> {
    query: Query<'a>,
    outcome: &'a str,
    count: &'a str,
    factors: Vec<String>,
    request: Value,
}

impl<'a> Observations<'a> {
    fn parse(body: &'a Map<String, Value>) -> Result<Self> {
        let input = Fields::new(
            body,
            &[
                "operation",
                "query",
                "outcome",
                "factors",
                "count",
                "target",
                "alpha",
                "min_group",
                "max_depth",
                "direction",
            ],
        )
        .map_err(|_| REQUEST)?;
        let query = Query::parse(&input)?;
        let outcome = input.string("outcome").map_err(|_| REQUEST)?;
        let count = input.string("count").map_err(|_| REQUEST)?;
        let factors = influencers::factor_names(&input).map_err(|_| REQUEST)?;
        let target = input.required("target").map_err(|_| REQUEST)?;
        if count == outcome
            || factors.iter().any(|f| f == count || f == outcome)
            || target.is_array()
            || target.is_object()
        {
            return Err(REQUEST);
        }
        let mut request =
            json!({"operation": "key_influencers", "factors": factors, "target": target});
        if let Some(direction) = body.get("direction") {
            if !matches!(direction.as_str(), Some("increase" | "decrease"))
                || !target.is_null()
                || body.contains_key("alpha")
                || body.contains_key("max_depth")
            {
                return Err(REQUEST);
            }
            request["direction"] = direction.clone();
        }
        for key in ["alpha", "min_group", "max_depth"] {
            if let Some(number) = input.optional(key) {
                if !number.is_number() {
                    return Err(REQUEST);
                }
                request[key] = number.clone();
            }
        }
        Ok(Self {
            query,
            outcome,
            count,
            factors,
            request,
        })
    }

    fn plan(self, model: Option<&Value>) -> Result<Value> {
        let Self {
            query,
            outcome,
            count,
            factors,
            mut request,
        } = self;
        let response = query.expression(outcome)?;
        let counter = query.expression(count)?;
        if query.select.len() != factors.len() + 2
            || response["kind"] != "field_ref"
            || counter["kind"] != "agg"
            || counter["name"] != "count"
        {
            return Err(QUERY);
        }
        let mut grouped = vec![response];
        let mut numeric = Vec::new();
        for alias in &factors {
            let expression = query.expression(alias)?;
            match expression["kind"].as_str() {
                Some("field_ref") => grouped.push(expression),
                Some("agg")
                    if matches!(expression["name"].as_str(), Some("avg" | "sum"))
                        && expression["distinct"] == false =>
                {
                    let [field] = expression["children"].as_array().ok_or(QUERY)?.as_slice() else {
                        return Err(QUERY);
                    };
                    if field["kind"] != "field_ref"
                        || !field["name"].is_string()
                        || !local(field, query.source)
                        || field["name"] == response["name"]
                    {
                        return Err(QUERY);
                    }
                    numeric.push((alias.as_str(), field));
                }
                _ => return Err(QUERY),
            }
        }
        if grouped.len() != query.groups.len() {
            return Err(QUERY);
        }
        for field in query.groups {
            let index = grouped
                .iter()
                .position(|&expected| expected == field)
                .ok_or(QUERY)?;
            grouped.swap_remove(index);
        }
        if (!numeric.is_empty() || request.get("direction").is_some())
            && (counter["distinct"] != false
                || !matches!(counter["children"].as_array().map(Vec::as_slice), Some([child]) if child == response))
        {
            return Err(QUERY);
        }
        let mut select = query.select.to_vec();
        let mut groups = query.groups.to_vec();
        if !numeric.is_empty() {
            if !local(response, query.source)
                || query
                    .filters
                    .iter()
                    .chain(query.selections)
                    .any(|predicate| !row_level(&predicate["expression"]))
            {
                return Err(QUERY);
            }
            let Some(model) = model else {
                let names = numeric
                    .iter()
                    .map(|(_, field)| &field["name"])
                    .collect::<Vec<_>>();
                return Ok(json!({"required_fields": names}));
            };
            let mut aliases = Vec::new();
            for (alias, field) in numeric {
                if !physical(model, query.source, &field["name"])? {
                    return Err(QUERY);
                }
                let item = select
                    .iter_mut()
                    .find(|item| item["alias"] == alias)
                    .ok_or(QUERY)?;
                item["expression"] = field.clone();
                groups.push(field.clone());
                aliases.push(alias);
            }
            request["numeric_factors"] = json!(aliases);
        }
        let sort = groups
            .iter()
            .map(|field| json!({"expression": field}))
            .collect::<Vec<_>>();
        Ok(json!({"request": request, "query": {
            "from_datasource": query.source, "select": select, "group_by": groups, "sort_by": sort,
        }}))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Field<'a> {
    entity: &'a str,
    name: &'a str,
}

impl<'a> Field<'a> {
    fn parse(value: &'a Value) -> Result<Self> {
        let raw = value.as_object().ok_or(REQUEST)?;
        let fields = Fields::new(raw, &["entity", "name"]).map_err(|_| REQUEST)?;
        let name = fields.string("name").map_err(|_| REQUEST)?;
        if name.is_empty() {
            return Err(REQUEST);
        }
        let entity = match raw.get("entity") {
            None => "",
            Some(value) => value.as_str().ok_or(REQUEST)?,
        };
        Ok(Self { entity, name })
    }

    fn expression(self) -> Value {
        json!({"kind": "field_ref", "name": self.name, "entity": self.entity})
    }

    fn projection(self, source: &str, alias: &str) -> Value {
        let field = self.expression();
        json!({"from_datasource": source, "select": [{"expression": field, "alias": alias}], "group_by": [field]})
    }
}

fn branches(body: &Map<String, Value>) -> Result<Value> {
    let input = Fields::new(
        body,
        &["operation", "query", "value", "candidates", "path", "mode"],
    )
    .map_err(|_| REQUEST)?;
    let query = Query::parse(&input)?;
    let value = input
        .required("value")
        .map_err(|_| REQUEST)?
        .as_str()
        .ok_or(QUERY)?;
    if query.select.len() != 1
        || !query.groups.is_empty()
        || !matches!(
            query.expression(value)?["kind"].as_str(),
            Some("agg" | "measure_ref")
        )
    {
        return Err(QUERY);
    }
    let mode = match body.get("mode") {
        None => "high",
        Some(mode) => mode.as_str().ok_or(REQUEST)?,
    };
    let candidates = input.array("candidates").map_err(|_| REQUEST)?;
    let path = input.array("path").map_err(|_| REQUEST)?;
    if !matches!(mode, "high" | "low")
        || !(1..=influencers::MAX_FACTORS).contains(&candidates.len())
        || path.len() > MAX_PATH
    {
        return Err(REQUEST);
    }
    let mut used = HashSet::new();
    let mut filters = Vec::new();
    for step in path {
        if step.as_object().is_none_or(|s| s.len() != 2) {
            return Err(REQUEST);
        }
        let field = Field::parse(&step["field"])?;
        let member = step.get("value").ok_or(REQUEST)?;
        if member.is_array() || member.is_object() {
            return Err(REQUEST);
        }
        used.insert(field);
        let op = if member.is_null() { "is_null" } else { "eq" };
        filters.push(json!({"op": op, "expression": field.expression()}));
    }
    let mut aliases = HashSet::from([value]);
    let mut queries = Vec::new();
    for candidate in candidates {
        if candidate.as_object().is_none_or(|c| c.len() != 2) {
            return Err(REQUEST);
        }
        let field = Field::parse(&candidate["field"])?;
        let alias = candidate["alias"].as_str().ok_or(REQUEST)?;
        if used.contains(&field) || !aliases.insert(alias) {
            return Err(REQUEST);
        }
        queries.push(field.projection(query.source, alias));
    }
    Ok(json!({"mode": mode, "queries": queries, "filters": filters}))
}

fn catalog(body: &Map<String, Value>, model: Option<&Value>) -> Result<Value> {
    let input = Fields::new(body, &["operation", "question", "datasource", "context"])
        .map_err(|_| REQUEST)?;
    let question = input.string("question").map_err(|_| REQUEST)?;
    let source = input.string("datasource").map_err(|_| REQUEST)?;
    if !ask::valid_question(question, source) {
        return Err(REQUEST);
    }
    let model = model.filter(|m| !m.is_null()).ok_or("model_unavailable")?;
    let entities = model["entities"].as_array().ok_or(REQUEST)?;
    if entities.len() != 1 && !entities.iter().any(|e| e["name"] == source) {
        return Err("unknown_datasource");
    }
    let scope = |entity: &Value| {
        if entity == source {
            json!("")
        } else {
            entity.clone()
        }
    };
    let mut measures = Vec::new();
    for measure in model["metrics"]
        .as_array()
        .ok_or(REQUEST)?
        .iter()
        .take(ask::MAX_MEASURES)
    {
        measures.push(json!({
            "name": measure["name"], "entity": scope(&measure["entity"]), "synonyms": measure["synonyms"],
        }));
    }
    if measures.is_empty() {
        return Err("no_measures");
    }
    let mut fields = Vec::new();
    let mut lookups = Vec::new();
    'entities: for entity in entities {
        let scoped = scope(&entity["name"]);
        for field in entity["fields"].as_array().ok_or(REQUEST)? {
            let name = field["name"].as_str().ok_or(REQUEST)?;
            if name.starts_with("__") {
                continue;
            }
            if lookups.len() < MAX_LOOKUPS
                && scoped == ""
                && matches!(field["data_type"].as_str(), Some("string" | "boolean"))
            {
                let mut query = Field { entity: "", name }.projection(source, "member");
                query["limit"] = json!(MAX_MEMBERS + 1);
                lookups.push(json!({"index": fields.len(), "query": query}));
            }
            fields.push(json!({
                "name": name, "entity": scoped, "data_type": field["data_type"], "synonyms": field["synonyms"],
            }));
            if fields.len() == ask::MAX_FIELDS {
                break 'entities;
            }
        }
    }
    Ok(json!({"lookups": lookups, "request": {
        "operation": "ask", "question": question, "datasource": source,
        "measures": measures, "fields": fields, "context": input.optional("context"),
    }}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execute;

    fn request() -> Value {
        let outcome = json!({"kind": "field_ref", "name": "churn", "entity": ""});
        let area = json!({"kind": "field_ref", "name": "area", "entity": ""});
        let price = json!({"kind": "field_ref", "name": "price", "entity": "orders"});
        json!({"operation": "plan", "body": {
            "operation": "key_influencers", "target": true, "outcome": "flag", "count": "n",
            "factors": ["area", "cost"], "query": {
                "from_datasource": "orders", "filters": [], "selections": [], "group_by": [area, outcome],
                "select": [
                    {"alias": "cost", "expression": {"kind": "agg", "name": "sum", "children": [price], "distinct": false}},
                    {"alias": "flag", "expression": outcome}, {"alias": "area", "expression": area},
                    {"alias": "n", "expression": {"kind": "agg", "name": "count", "children": [outcome], "distinct": false}},
                ]
            }
        }})
    }

    #[test]
    fn requires_matching_physical_field_before_emitting_queries() {
        let mut packet = request();
        assert_eq!(
            execute(&packet).unwrap(),
            json!({"required_fields": ["price"]})
        );
        packet["model"] = json!([{"entity": "other", "name": "price", "data_type": "decimal", "calculated": false}]);
        assert_eq!(execute(&packet), Err(QUERY));
        packet["model"][0]["entity"] = json!("orders");
        let plan = execute(&packet).unwrap();
        assert_eq!(plan["request"]["numeric_factors"], json!(["cost"]));
        let expression = &plan["query"]["select"][0]["expression"];
        assert_eq!(expression["kind"], "field_ref");
        assert_eq!(expression, &plan["query"]["group_by"][2]);
        assert_eq!(expression, &plan["query"]["sort_by"][2]["expression"]);
    }

    #[test]
    fn rejects_incomplete_or_preaggregated_observations() {
        for key in ["limit", "offset"] {
            let mut packet = request();
            packet["body"]["query"][key] = json!(0);
            assert_eq!(execute(&packet), Err(QUERY));
        }
        let mut packet = request();
        let query = &mut packet["body"]["query"];
        query["group_by"][1] = query["group_by"][0].clone();
        assert_eq!(execute(&packet), Err(QUERY));
        let mut packet = request();
        packet["body"]["query"]["select"][3]["expression"]["distinct"] = json!(true);
        assert_eq!(execute(&packet), Err(QUERY));
    }
}
