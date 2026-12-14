use crate::Result;
use dataviz_pycompat::strip as py_strip;
use serde_json::{Map, Value, json};
use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub const SCHEMA_VERSION: &str = "2.1.0";
pub(crate) const ROLES: &[&str] = &[
    "x_axis",
    "y_axis",
    "color",
    "size",
    "label",
    "tooltip",
    "row",
    "column",
    "value",
    "series",
    "filter_target",
    "target_metric",
    "comparison_metric",
];
const AGGS: &[&str] = &[
    "sum",
    "avg",
    "count",
    "count_distinct",
    "min",
    "max",
    "median",
];

const MAX_COMPILE_VISITS: usize = 100_000;
const MAX_COMPILE_DEPTH: usize = 64;

struct CompileBudget {
    remaining: usize,
    exhausted: bool,
}

impl CompileBudget {
    fn visit(&mut self, depth: usize) -> Result<()> {
        if depth > MAX_COMPILE_DEPTH || self.remaining == 0 {
            self.exhausted = true;
            return Err("render-plan compilation budget exceeded".into());
        }
        self.remaining -= 1;
        Ok(())
    }

    fn input(&mut self, node: &Value, depth: usize) -> Result<()> {
        self.visit(depth)?;
        match node {
            Value::Array(values) => {
                for child in values {
                    self.input(child, depth + 1)?;
                }
            }
            Value::Object(values) => {
                for child in values.values() {
                    self.input(child, depth + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn array<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}
fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}
fn hidden(v: &Value) -> bool {
    v["hidden"] == true
}
fn expr(kind: &str, name: &str, entity: &str) -> Value {
    json!({"kind":kind,"name":name,"entity":entity,"value":null,"data_type":"unknown","op":"","distinct":false,"children":[]})
}
fn add_role(roles: &mut Map<String, Value>, role: &str, reference: &str) {
    if roles
        .iter()
        .any(|(k, v)| (k == role || k.starts_with(&format!("{role}_"))) && v == reference)
    {
        return;
    }
    let mut key = role.to_owned();
    let mut i = 1;
    while roles.contains_key(&key) {
        i += 1;
        key = format!("{role}_{i}");
    }
    roles.insert(key, json!(reference));
}
struct ModelLookup<'a> {
    escapes: &'a Value,
    metrics: HashMap<&'a str, &'a Value>,
    parameters: HashSet<&'a str>,
    fields: HashMap<&'a str, Option<(&'a str, &'a str)>>,
    qualified_fields: HashMap<(&'a str, &'a str), Option<(&'a str, &'a str)>>,
    entity_name_lengths: HashSet<usize>,
    expressions: HashMap<(&'a str, &'a str), &'a Value>,
}

impl<'a> ModelLookup<'a> {
    fn new(model: &'a Value, escapes: &'a Value) -> Self {
        let mut lookup = Self {
            escapes,
            metrics: HashMap::new(),
            parameters: array(model, "parameters")
                .iter()
                .map(|p| s(p, "name"))
                .collect(),
            fields: HashMap::new(),
            qualified_fields: HashMap::new(),
            entity_name_lengths: HashSet::new(),
            expressions: HashMap::new(),
        };
        for metric in array(model, "metrics") {
            lookup.metrics.entry(s(metric, "name")).or_insert(metric);
        }
        let mut entities = HashSet::new();
        for entity in array(model, "entities") {
            let entity_name = s(entity, "name");
            let first_entity = entities.insert(entity_name);
            for field in array(entity, "fields") {
                lookup.entity_name_lengths.insert(entity_name.len());
                let field_name = s(field, "name");
                lookup
                    .fields
                    .entry(field_name)
                    .and_modify(|entry| *entry = None)
                    .or_insert(Some((entity_name, field_name)));
                lookup
                    .qualified_fields
                    .entry((entity_name, field_name))
                    .and_modify(|entry| *entry = None)
                    .or_insert(Some((entity_name, field_name)));
                if first_entity {
                    lookup
                        .expressions
                        .entry((entity_name, field_name))
                        .or_insert(&field["expression"]);
                }
            }
        }
        lookup
    }

    fn field(&self, name: &str) -> Result<(String, String)> {
        let mut candidates =
            self.fields
                .get(name)
                .into_iter()
                .chain(name.match_indices('.').filter_map(|(index, _)| {
                    if !self.entity_name_lengths.contains(&index) {
                        return None;
                    }
                    self.qualified_fields
                        .get(&(&name[..index], &name[index + 1..]))
                }));
        candidates
            .next()
            .copied()
            .flatten()
            .filter(|_| candidates.next().is_none())
            .map(|(entity, field)| (entity.into(), field.into()))
            .ok_or_else(|| {
                format!(
                    "field {} is missing or ambiguous",
                    py_repr(name, self.escapes)
                )
                .into()
            })
    }
}

fn reference(lookup: &ModelLookup<'_>, name: &str) -> String {
    let kind = if lookup.metrics.contains_key(name) {
        "measure"
    } else if lookup.parameters.contains(name) {
        "parameter"
    } else {
        "field"
    };
    format!("{kind}:{name}")
}
fn dependencies(
    lookup: &ModelLookup<'_>,
    node: &Value,
    seen: &BTreeSet<(String, String, String)>,
    sources: &mut BTreeSet<String>,
    budget: &mut CompileBudget,
    depth: usize,
    context: &str,
) -> Result<()> {
    budget.visit(depth)?;
    match s(node, "kind") {
        "opaque" => return Err("opaque expression cannot be executed".into()),
        "measure_ref" => {
            let metric = lookup.metrics.get(s(node, "name")).ok_or_else(|| {
                format!(
                    "metric {} is missing",
                    py_repr(s(node, "name"), lookup.escapes)
                )
            })?;
            let identity = ("measure".into(), "".into(), s(metric, "name").into());
            if seen.contains(&identity) {
                return Err("cyclic metric dependency".into());
            }
            let mut nested = seen.clone();
            nested.insert(identity);
            dependencies(
                lookup,
                &metric["expression"],
                &nested,
                sources,
                budget,
                depth + 1,
                s(metric, "entity"),
            )?;
        }
        "field_ref" => {
            let entity = if s(node, "entity").is_empty() {
                context
            } else {
                s(node, "entity")
            };
            let name = if entity.is_empty() {
                s(node, "name").to_owned()
            } else {
                format!("{entity}.{}", s(node, "name"))
            };
            let (entity, field) = lookup.field(&name)?;
            sources.insert(entity.clone());
            let identity = ("field".into(), entity.clone(), field.clone());
            if seen.contains(&identity) {
                return Err("cyclic calculated field dependency".into());
            }
            if let Some(expression) = lookup
                .expressions
                .get(&(entity.as_str(), field.as_str()))
                .filter(|v| !v.is_null())
            {
                let mut nested = seen.clone();
                nested.insert(identity);
                dependencies(
                    lookup,
                    expression,
                    &nested,
                    sources,
                    budget,
                    depth + 1,
                    &entity,
                )?;
            }
        }
        _ => {}
    }
    for child in array(node, "children") {
        dependencies(lookup, child, seen, sources, budget, depth + 1, context)?;
    }
    Ok(())
}
fn resolve(
    lookup: &ModelLookup<'_>,
    name: &str,
    _seen: &BTreeSet<String>,
    sources: &mut BTreeSet<String>,
    budget: &mut CompileBudget,
    depth: usize,
) -> Result<Value> {
    let expression = if lookup.metrics.contains_key(name) {
        expr("measure_ref", name, "")
    } else if lookup.parameters.contains(name) {
        return Ok(expr("parameter_ref", name, ""));
    } else {
        let (entity, field) = lookup.field(name)?;
        expr("field_ref", &field, &entity)
    };
    dependencies(
        lookup,
        &expression,
        &BTreeSet::new(),
        sources,
        budget,
        depth,
        "",
    )?;
    Ok(expression)
}
fn resolve_field(
    lookup: &ModelLookup<'_>,
    name: &str,
    _seen: &BTreeSet<String>,
    sources: &mut BTreeSet<String>,
    budget: &mut CompileBudget,
    depth: usize,
) -> Result<Value> {
    let (entity, field) = lookup.field(name)?;
    let expression = expr("field_ref", &field, &entity);
    dependencies(
        lookup,
        &expression,
        &BTreeSet::new(),
        sources,
        budget,
        depth,
        "",
    )?;
    Ok(expression)
}
fn aggregated(
    lookup: &ModelLookup<'_>,
    node: &Value,
    seen: &BTreeSet<String>,
    budget: &mut CompileBudget,
    depth: usize,
) -> Result<bool> {
    budget.visit(depth)?;
    if s(node, "kind") == "agg" {
        return Ok(true);
    }
    let dependency = match s(node, "kind") {
        "measure_ref" => {
            let metric = lookup.metrics.get(s(node, "name")).ok_or_else(|| {
                format!(
                    "metric {} is missing",
                    py_repr(s(node, "name"), lookup.escapes)
                )
            })?;
            Some((
                format!("measure:{}", s(node, "name")),
                &metric["expression"],
            ))
        }
        "field_ref" => {
            let name = if s(node, "entity").is_empty() {
                s(node, "name").to_owned()
            } else {
                format!("{}.{}", s(node, "entity"), s(node, "name"))
            };
            let (entity, field) = lookup.field(&name)?;
            lookup
                .expressions
                .get(&(entity.as_str(), field.as_str()))
                .map(|expression| (format!("field:{entity}.{field}"), *expression))
        }
        _ => None,
    };
    if let Some((reference, nested)) = dependency
        && !nested.is_null()
    {
        if seen.contains(&reference) {
            return Err("cyclic expression dependency".into());
        }
        let mut seen = seen.clone();
        seen.insert(reference);
        if aggregated(lookup, nested, &seen, budget, depth + 1)? {
            return Ok(true);
        }
    }
    for child in array(node, "children") {
        if aggregated(lookup, child, seen, budget, depth + 1)? {
            return Ok(true);
        }
    }
    Ok(false)
}

struct SemanticScopes<'a> {
    escapes: &'a Value,
    targets: BTreeMap<String, BTreeSet<String>>,
    folds: BTreeMap<String, String>,
}

fn semantic_filter_scopes<'a>(
    presentation: &Value,
    folds: &Value,
    escapes: &'a Value,
) -> SemanticScopes<'a> {
    let mut scopes = SemanticScopes {
        escapes,
        targets: BTreeMap::new(),
        folds: folds
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, value)| (key.clone(), value.as_str().unwrap_or("").to_owned()))
            .collect(),
    };
    let all: BTreeSet<String> = array(presentation, "pages")
        .iter()
        .flat_map(|p| array(p, "visuals"))
        .map(|v| s(v, "visual_id").into())
        .collect();
    scopes.targets.insert("report".into(), all.clone());
    scopes.targets.insert("workbook".into(), all);
    for (index, page) in array(presentation, "pages").iter().enumerate() {
        let ids: BTreeSet<String> = array(page, "visuals")
            .iter()
            .map(|v| s(v, "visual_id").into())
            .collect();
        for value in [
            s(page, "page_id"),
            s(page, "name"),
            s(page, "display_name"),
            &(index + 1).to_string(),
        ] {
            if value.is_empty() {
                continue;
            }
            let alias = scopes
                .folds
                .get(value)
                .cloned()
                .unwrap_or_else(|| value.to_lowercase());
            if !alias.starts_with("page:") && !alias.starts_with("visual:") {
                scopes
                    .targets
                    .entry(alias.clone())
                    .or_default()
                    .extend(ids.iter().cloned());
            }
            scopes
                .targets
                .entry(format!("page:{alias}"))
                .or_default()
                .extend(ids.iter().cloned());
        }
        for visual in array(page, "visuals") {
            let id = s(visual, "visual_id");
            let folded = scopes
                .folds
                .get(id)
                .cloned()
                .unwrap_or_else(|| id.to_lowercase());
            scopes
                .targets
                .entry(format!("visual:{folded}"))
                .or_default()
                .insert(id.into());
        }
    }
    scopes
}

fn semantic_filter_applies(
    filter: &Value,
    visual: &str,
    scopes: &SemanticScopes<'_>,
) -> Result<bool> {
    if filter.get("applies_to").is_some_and(|v| !v.is_array()) {
        return Err("semantic filter scopes must be an array".into());
    }
    let mut normalized = Vec::new();
    for token in array(filter, "applies_to") {
        let token = py_strip(
            token
                .as_str()
                .ok_or("semantic filter scope must be a string")?,
        );
        let mut scope = scopes
            .folds
            .get(token)
            .cloned()
            .unwrap_or_else(|| token.to_lowercase());
        if scope.is_empty() {
            return Err(format!(
                "filter {} has an empty scope",
                py_repr(s(filter, "name"), scopes.escapes)
            )
            .into());
        }
        if let Some((prefix, target)) = scope.split_once(':')
            && matches!(prefix, "page" | "visual")
        {
            scope = format!("{prefix}:{}", py_strip(target));
        }
        normalized.push(scope);
    }
    if normalized.is_empty() {
        normalized.push("report".into());
    }
    let unknown: BTreeSet<_> = normalized
        .iter()
        .filter(|scope| {
            !scopes.targets.contains_key(*scope)
                && !scope
                    .split_once(':')
                    .is_some_and(|(p, t)| matches!(p, "page" | "visual") && !py_strip(t).is_empty())
        })
        .collect();
    if !unknown.is_empty() {
        let unknown = unknown
            .iter()
            .map(|s| py_repr(s, scopes.escapes))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "filter {} has unknown scope(s): [{unknown}]",
            py_repr(s(filter, "name"), scopes.escapes)
        )
        .into());
    }
    Ok(normalized.iter().any(|scope| {
        scopes
            .targets
            .get(scope)
            .is_some_and(|ids| ids.contains(visual))
    }))
}

fn semantic_predicate(
    op: &str,
    expression: Value,
    values: &[Value],
    escapes: &Value,
) -> Result<Value> {
    const OPS: &[&str] = &[
        "between",
        "contains",
        "ends_with",
        "eq",
        "gt",
        "gte",
        "in",
        "is_not_null",
        "is_null",
        "lt",
        "lte",
        "ne",
        "not_contains",
        "not_ends_with",
        "not_in",
        "not_starts_with",
        "relative_date",
        "starts_with",
    ];
    if !OPS.contains(&op) {
        let allowed = OPS
            .iter()
            .map(|s| py_repr(s, escapes))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "op no permitido: {}; allowlist=[{allowed}]",
            py_repr(op, escapes)
        )
        .into());
    }
    let reason = match op {
        "is_null" | "is_not_null" if !values.is_empty() => Some(format!("{op} no admite valores")),
        "in" | "not_in" if values.is_empty() => Some(format!("{op} requiere al menos un valor")),
        "between" if values.len() != 2 => Some("between requiere exactamente dos valores".into()),
        "relative_date" if values.len() != 4 => {
            Some("relative_date requiere cuatro valores".into())
        }
        "is_null" | "is_not_null" | "in" | "not_in" | "between" | "relative_date" => None,
        _ if values.len() != 1 => Some(format!("{op} requiere exactamente un valor")),
        _ => None,
    };
    if let Some(reason) = reason {
        return Err(reason.into());
    }
    if values.iter().any(|v| v.is_array() || v.is_object()) {
        return Err("semantic filter values must contain scalars".into());
    }
    Ok(json!({"op":op,"expression":expression,"values":values}))
}

fn query(
    model: &Value,
    lookup: &ModelLookup<'_>,
    visual: &Value,
    page: &str,
    interaction: Option<&Value>,
    semantic_scopes: &SemanticScopes<'_>,
    budget: &mut CompileBudget,
) -> Result<(Map<String, Value>, Value)> {
    if visual
        .get("properties")
        .and_then(|properties| properties.get("query_unavailable_reason"))
        .is_some()
    {
        return Err("source query has no exact translation".into());
    }
    let mut roles = Map::new();
    let mut projections = Map::new();
    let mut sort_by: Vec<(Value, &str)> = Vec::new();
    let mut sources = BTreeSet::new();
    let hidden_sorts = match visual["properties"].get("sort_by_columns") {
        None => None,
        Some(Value::Object(map))
            if map
                .values()
                .all(|v| v.as_str().is_some_and(|t| !t.is_empty())) =>
        {
            Some(map)
        }
        Some(_) => return Err("sort_by_columns must map binding ids to field names".into()),
    };
    for binding in array(visual, "bindings") {
        let role = s(binding, "role");
        if !ROLES.contains(&role) {
            continue;
        }
        let mut expression = resolve(
            lookup,
            s(binding, "field_name"),
            &BTreeSet::new(),
            &mut sources,
            budget,
            0,
        )?;
        let aggregation = s(binding, "aggregation");
        if !aggregation.is_empty() {
            if !AGGS.contains(&aggregation) || s(&expression, "kind") != "field_ref" {
                return Err(
                    "binding aggregation requires an allowed aggregate over a field".into(),
                );
            }
            let mut aggregate = expr("agg", aggregation, "");
            aggregate["children"] = json!([expression]);
            expression = aggregate;
        }
        let mut reference = reference(lookup, s(binding, "field_name"));
        if s(&expression, "kind") == "parameter_ref" {
            add_role(&mut roles, role, &reference);
            continue;
        }
        let mut alias = reference.split_once(':').unwrap().1.to_owned();
        if projections.get(&alias).is_some_and(|v| *v != expression) {
            alias = format!(
                "{alias}__{}",
                if aggregation.is_empty() {
                    "value"
                } else {
                    aggregation
                }
            );
            if projections.get(&alias).is_some_and(|v| *v != expression) {
                return Err("binding aliases collide".into());
            }
            reference = format!("field:{alias}");
        }
        if !binding["sort_order"].is_null() {
            let direction = s(binding, "sort_order");
            if !matches!(direction, "asc" | "desc") {
                return Err("binding sort_order must be asc or desc".into());
            }
            let target = hidden_sorts
                .and_then(|map| map.get(s(binding, "binding_id")))
                .cloned()
                .unwrap_or_else(|| expression.clone());
            sort_by.push((target, direction));
        }
        projections.insert(alias, expression);
        add_role(&mut roles, role, &reference);
    }
    if projections.is_empty() {
        return Ok((roles, Value::Null));
    }
    let mut filters = Vec::new();
    for filter in array(model, "filters") {
        if !semantic_filter_applies(filter, s(visual, "visual_id"), semantic_scopes)? {
            continue;
        }
        let target = &filter["target"];
        let target = match s(target, "kind") {
            "field_ref" => {
                let name = if s(target, "entity").is_empty() {
                    s(target, "name").to_owned()
                } else {
                    format!("{}.{}", s(target, "entity"), s(target, "name"))
                };
                let mut resolved =
                    resolve_field(lookup, &name, &BTreeSet::new(), &mut sources, budget, 0)?;
                if let Some(data_type) = target.get("data_type") {
                    if !data_type.as_str().is_some_and(|kind| {
                        matches!(
                            kind,
                            "string"
                                | "integer"
                                | "decimal"
                                | "boolean"
                                | "date"
                                | "datetime"
                                | "time"
                                | "binary"
                                | "variant"
                                | "unknown"
                        )
                    }) {
                        return Err("semantic filter data_type is not a known DataType".into());
                    }
                    resolved["data_type"] = data_type.clone();
                }
                resolved
            }
            "measure_ref" => resolve(
                lookup,
                s(target, "name"),
                &BTreeSet::new(),
                &mut sources,
                budget,
                0,
            )?,
            kind => {
                return Err(format!(
                    "filter {} has unsupported target kind {}",
                    py_repr(s(filter, "name"), lookup.escapes),
                    py_repr(kind, lookup.escapes)
                )
                .into());
            }
        };
        if aggregated(lookup, &target, &BTreeSet::new(), budget, 0)? {
            return Err(format!("filter {} requires an aggregate predicate; row filters cannot represent it exactly", py_repr(s(filter,"name"), lookup.escapes)).into());
        }
        filters.push(semantic_predicate(
            s(filter, "operator"),
            target,
            match filter.get("values") {
                None => &[],
                Some(values) => values
                    .as_array()
                    .ok_or("semantic filter values must be an array")?,
            },
            lookup.escapes,
        )?);
    }
    if let Some(interaction) = interaction {
        let conditions = array(interaction, "global_filters").iter().chain(
            array(interaction, "pages").iter().flat_map(|p| {
                array(p, "filters")
                    .iter()
                    .filter(move |c| s(p, "page_id") == page || s(c, "scope") == "workbook")
            }),
        );
        for c in conditions {
            let targets = array(c, "target_visual_ids");
            if s(c, "scope") == "visual" && targets.is_empty() {
                return Err("visual filter requires explicit target visual ids".into());
            }
            if !targets.is_empty() && !targets.iter().any(|t| t == s(visual, "visual_id")) {
                continue;
            }
            let op = match s(c, "operator") {
                "equals" => "eq",
                "not_equals" => "ne",
                "greater_than" => "gt",
                "less_than" => "lt",
                op @ ("is_not_null" | "relative_date" | "in" | "not_in" | "between"
                | "contains" | "not_contains" | "starts_with" | "not_starts_with"
                | "ends_with" | "not_ends_with") => op,
                op => {
                    return Err(format!(
                        "filter operator {} has no exact query translation",
                        py_repr(op, lookup.escapes)
                    )
                    .into());
                }
            };
            let values = array(c, "values");
            let resolver = if matches!(op, "relative_date" | "is_not_null")
                || s(c, "target_field").contains('.')
            {
                resolve_field
            } else {
                resolve
            };
            let expression = resolver(
                lookup,
                s(c, "target_field"),
                &BTreeSet::new(),
                &mut sources,
                budget,
                0,
            )?;
            filters.push(semantic_predicate(op, expression, values, lookup.escapes)?);
        }
    }
    let mut aggregate_flags: Vec<_> = projections
        .values()
        .map(|v| aggregated(lookup, v, &BTreeSet::new(), budget, 0))
        .collect::<Result<_>>()?;
    let grouped = aggregate_flags.iter().any(|v| *v);
    let mut sort_keys = Vec::new();
    for (target, direction) in sort_by {
        let expression = if let Value::String(name) = target {
            let expression = resolve(lookup, &name, &BTreeSet::new(), &mut sources, budget, 0)?;
            if s(&expression, "kind") != "field_ref" {
                return Err("sort_by_columns target must be a field".into());
            }
            let alias = format!("__sort_{}", sort_keys.len());
            if projections.contains_key(&alias) {
                return Err("binding aliases collide".into());
            }
            projections.insert(alias, expression.clone());
            aggregate_flags.push(false);
            expression
        } else {
            target
        };
        sort_keys.push(json!({"expression":expression,"direction":direction}));
    }
    if sources.is_empty() && array(model, "entities").len() == 1 {
        sources.insert(s(&model["entities"][0], "name").into());
    }
    let limit = &visual["properties"]["query_limit"];
    if !limit.is_null() && !crate::nonnegative_integer(limit) {
        return Err("query_limit must be a non-negative integer".into());
    }
    let Some(source) = crate::query_source(&sources, grouped, &model["lookups"]) else {
        return Err("visual query requires exactly one unambiguous entity; cross-source joins are not inferred".into());
    };
    let group_by: Vec<_> = projections
        .values()
        .zip(aggregate_flags)
        .filter_map(|(v, aggregated)| (!aggregated).then_some(v))
        .collect();
    let select: Vec<_> = projections
        .iter()
        .map(|(alias, e)| json!({"alias":alias,"expression":e}))
        .collect();
    Ok((
        roles,
        crate::initial_window(
            json!({"from_datasource":source,"select":select,"group_by":group_by,"filters":filters,"sort_by":sort_keys,"limit":limit,"parameters":{},"selections":[]}),
            visual["properties"].get("data_reduction"),
        ),
    ))
}
pub fn analysis_plan(visual: &mut Value) {
    if matches!(s(visual, "kind"), "decomposition_tree" | "key_influencers")
        && !visual["query"].is_null()
        && project_analysis(visual).is_none()
    {
        visual["query"] = Value::Null;
    }
}

fn project_analysis(visual: &mut Value) -> Option<()> {
    let roles = visual["data_roles"].as_object()?;
    let query = &visual["query"];
    let items = array(query, "select");
    let groups = array(query, "group_by");
    let lookup = |reference: &Value| {
        let alias = reference.as_str()?.split_once(':')?.1;
        items.iter().find(|item| item["alias"] == alias)
    };
    let target = lookup(roles.get("value")?)?;
    let mut dimensions = roles
        .iter()
        .filter(|(key, _)| *key == "x_axis" || key.starts_with("x_axis_"))
        .collect::<Vec<_>>();
    dimensions.sort_by_key(|(key, _)| {
        key.strip_prefix("x_axis_")
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(1)
    });
    if dimensions.is_empty() || roles.contains_key("value_2") || !query["limit"].is_null() {
        return None;
    }
    let mut fields = Vec::new();
    for (_, reference) in dimensions {
        let item = lookup(reference)?;
        let expression = &item["expression"];
        if item == target || expression["kind"] != "field_ref" || !groups.contains(expression) {
            return None;
        }
        fields.push(
            json!({"alias":item["alias"],"entity":expression["entity"],"name":expression["name"]}),
        );
    }
    let expression = &target["expression"];
    if visual["kind"] == "key_influencers" {
        if expression["kind"] != "field_ref"
            || !groups.contains(expression)
            || items.iter().any(|item| item["alias"] == "__observations")
        {
            return None;
        }
        let mut count = expr("agg", "count", "");
        count["children"] = json!([expression]);
        visual["query"]["select"]
            .as_array_mut()?
            .push(json!({"alias":"__observations","expression":count}));
        visual["data_roles"]["observations"] = json!("field:__observations");
    } else {
        if groups.contains(expression) || !matches!(s(expression, "kind"), "agg" | "measure_ref") {
            return None;
        }
        let value = roles.get("value")?.clone();
        visual["query"]["select"] = json!([target]);
        visual["query"]["group_by"] = json!([]);
        visual["query"]["sort_by"] = json!([]);
        visual["data_roles"] = json!({"value":value});
        visual["explain_by"] = Value::Array(fields);
    }
    Some(())
}

fn diagnostic(kind: &str, name: &str, page: &str, reason: &str) -> Value {
    json!({"kind":kind,"name":name,"page_id":page,"reason":reason})
}
fn visual(
    name: &str,
    kind: &str,
    roles: Map<String, Value>,
    page: &str,
    title: &str,
    geometry: Value,
    query: Value,
) -> Value {
    json!({"name":name,"kind":kind,"data_roles":roles,"page":page,"title":title,"geometry":geometry,"query":query,"forecast":null})
}
fn intent_kind(intent: &str) -> &str {
    match intent {
        "kpi_card" => "kpi",
        "pivot_matrix" => "matrix",
        "slicer_filter" => "slicer",
        "bar"
        | "stacked_bar"
        | "percent_stacked_bar"
        | "column"
        | "stacked_column"
        | "percent_stacked_column"
        | "line"
        | "area"
        | "stacked_area"
        | "ribbon"
        | "packed_bubbles"
        | "gantt"
        | "pie"
        | "donut"
        | "scatter"
        | "treemap"
        | "heatmap"
        | "funnel"
        | "histogram"
        | "box_plot"
        | "bullet"
        | "pareto"
        | "lollipop"
        | "combo"
        | "map"
        | "table"
        | "waterfall"
        | "gauge"
        | "text_box"
        | "container"
        | "image"
        | "custom_visual" => intent,
        _ => "custom_visual",
    }
}
const SHARED_FORMAT_KINDS: &[&str] = &[
    "area",
    "bar",
    "column",
    "combo",
    "donut",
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
fn visual_format<'a>(lookup: &ModelLookup<'_>, v: &'a Value, kind: &str) -> Option<&'a str> {
    let bindings = array(v, "bindings");
    if matches!(kind, "card" | "kpi" | "decomposition_tree") {
        return ["value", "y_axis", "label"].into_iter().find_map(|role| {
            bindings.iter().find_map(|binding| {
                (s(binding, "role") == role && !s(binding, "format_string").is_empty())
                    .then(|| s(binding, "format_string"))
            })
        });
    }
    if !SHARED_FORMAT_KINDS.contains(&kind) {
        return None;
    }
    let mut formats = BTreeSet::new();
    let mut quantities = BTreeSet::new();
    let mut formatted = BTreeSet::new();
    for binding in bindings {
        let name = s(binding, "field_name");
        let aggregation = s(binding, "aggregation");
        let counted = matches!(aggregation, "count" | "count_distinct");
        if !counted
            && !matches!(aggregation, "sum" | "avg" | "min" | "max" | "median")
            && (!aggregation.is_empty() || !lookup.metrics.contains_key(name))
        {
            continue;
        }
        quantities.insert((name, aggregation));
        let format = s(binding, "format_string");
        if !counted && !format.is_empty() {
            formats.insert(format);
            formatted.insert((name, aggregation));
        }
    }
    if formats.len() != 1 || quantities != formatted {
        return None;
    }
    formats.into_iter().next()
}
pub fn compile(
    model: &Value,
    presentation: Option<&Value>,
    interaction: Option<&Value>,
    folds: &Value,
    escapes: &Value,
) -> Result<Value> {
    let mut budget = CompileBudget {
        remaining: MAX_COMPILE_VISITS,
        exhausted: false,
    };
    for input in [Some(model), presentation, interaction]
        .into_iter()
        .flatten()
    {
        budget.input(input, 0)?;
    }
    if model
        .get("filters")
        .is_some_and(|filters| !filters.is_array())
    {
        return Err("semantic model filters must be an array".into());
    }
    if presentation.is_none() && interaction.is_some() {
        return Err("compile requires presentation when interaction is provided".into());
    }
    let mut visuals = Vec::new();
    let mut diagnostics = Vec::new();
    let mut interactions = Vec::new();
    let mut body =
        json!({"schema_version":SCHEMA_VERSION,"description":"","visuals":[],"interactions":[]});
    if let Some(presentation) = presentation {
        let lookup = LazyCell::new(|| ModelLookup::new(model, escapes));
        let semantic_scopes = semantic_filter_scopes(presentation, folds, escapes);
        let mut names = BTreeSet::new();
        for page in array(presentation, "pages") {
            for v in array(page, "visuals") {
                let name = s(v, "visual_id");
                let page_id = s(page, "page_id");
                if v["is_visible"] == false {
                    diagnostics.push(diagnostic(
                        "visual",
                        name,
                        page_id,
                        "visual is authored hidden and cannot be represented as a rendered visual",
                    ));
                    continue;
                }
                if name.trim().is_empty() || !names.insert(name) {
                    return Err("empty or duplicate visual name".into());
                }
                let mut fallback = Map::new();
                for b in array(v, "bindings") {
                    if ROLES.contains(&s(b, "role")) {
                        add_role(
                            &mut fallback,
                            s(b, "role"),
                            &reference(&lookup, s(b, "field_name")),
                        );
                    }
                }
                let (roles, mut query) = match query(
                    model,
                    &lookup,
                    v,
                    page_id,
                    interaction,
                    &semantic_scopes,
                    &mut budget,
                ) {
                    Ok(q) => q,
                    Err(e) if budget.exhausted => return Err(e),
                    Err(e) => {
                        diagnostics.push(diagnostic(
                            "query",
                            name,
                            page_id,
                            &format!("Executable query unavailable: {e}"),
                        ));
                        (fallback, Value::Null)
                    }
                };
                let mut geometry = v["geometry"].clone();
                if let Some(g) = geometry.as_object_mut() {
                    g.remove("padding");
                }
                let kind = match (
                    intent_kind(s(v, "intent")),
                    s(&v["properties"], "pbir_visual_type"),
                ) {
                    ("custom_visual", "decompositionTreeVisual") => "decomposition_tree",
                    ("custom_visual", "keyDriversVisual") => "key_influencers",
                    ("custom_visual", "qnaVisual") => "qna",
                    (kind, _) => kind,
                };
                let custom = if kind == "custom_visual"
                    && !v["properties"]["custom_visual_spec"].is_null()
                {
                    Some(crate::custom_spec(&v["properties"]["custom_visual_spec"])?)
                } else {
                    None
                };
                if let Some(spec) = &custom
                    && let Some(q) = query.as_object_mut()
                {
                    let points = spec.max_data_points;
                    let limit = q
                        .get("limit")
                        .and_then(Value::as_i64)
                        .map_or(points, |limit| limit.min(points));
                    q.insert("limit".into(), json!(limit));
                }
                let mut compiled_visual =
                    visual(name, kind, roles, page_id, s(v, "title"), geometry, query);
                analysis_plan(&mut compiled_visual);
                if let Some(format) = visual_format(&lookup, v, kind) {
                    compiled_visual["format_string"] = json!(format);
                }
                if let Some(spec) = custom {
                    compiled_visual["custom_spec"] = spec.normalized;
                }
                visuals.push(compiled_visual);
            }
        }
        if let Some(i) = interaction {
            derive_interactions(i, &mut interactions, &mut diagnostics);
        }
        body["description"] =
            json!("DataVIZ render plan derived from the durable three-IR snapshot");
        body["metadata"] = json!({"derivation":if interaction.is_some() {"semantic+presentation+interaction"} else {"semantic+presentation"}});
        if !diagnostics.is_empty() {
            body["metadata"]["diagnostics"] = json!(diagnostics);
        }
    } else {
        for m in array(model, "metrics").iter().filter(|m| !hidden(m)) {
            let mut roles = Map::new();
            roles.insert("value".into(), json!(format!("measure:{}", s(m, "name"))));
            let mut card = visual(
                &format!("card_{}", s(m, "name")),
                "card",
                roles,
                "",
                "",
                json!({}),
                Value::Null,
            );
            if !s(m, "format_string").is_empty() {
                card["format_string"] = m["format_string"].clone();
            }
            visuals.push(card);
        }
        for e in array(model, "entities").iter().filter(|e| !hidden(e)) {
            let roles = array(e, "fields")
                .iter()
                .filter(|f| !hidden(f))
                .map(|f| {
                    (
                        s(f, "name").into(),
                        json!(format!("entity:{}.{}", s(e, "name"), s(f, "name"))),
                    )
                })
                .collect();
            visuals.push(visual(
                &format!("table_{}", s(e, "name")),
                "table",
                roles,
                "",
                "",
                json!({}),
                Value::Null,
            ));
        }
    }
    body["visuals"] = json!(visuals);
    body["interactions"] = json!(interactions);
    Ok(body)
}
fn interaction(name: &str, source: &str, target: &str, kind: &str) -> Value {
    json!({"name":name,"source":source,"target":target,"kind":kind,"data_role":"","values":[]})
}
fn derive_interactions(i: &Value, out: &mut Vec<Value>, diags: &mut Vec<Value>) {
    for p in array(i, "pages") {
        let page = s(p, "page_id");
        for r in array(p, "cross_filters") {
            if s(r, "behavior") == "none" {
                diags.push(diagnostic(
                    "cross_filter",
                    s(r, "rule_id"),
                    page,
                    "cross-filter behavior 'none' is not representable as an interaction",
                ));
                continue;
            }
            for t in array(r, "target_visual_ids") {
                let target = t.as_str().unwrap_or("");
                out.push(interaction(
                    &format!("{}->{target}", s(r, "rule_id")),
                    s(r, "source_visual_id"),
                    target,
                    s(r, "behavior"),
                ));
            }
        }
        for d in array(p, "drills") {
            out.push(interaction(
                s(d, "drill_id"),
                s(d, "target_visual_id"),
                s(d, "target_visual_id"),
                "drill",
            ));
        }
        for n in array(p, "navigations") {
            if s(n, "kind") == "page_nav" && !s(n, "target_page_id").is_empty() {
                out.push(interaction(
                    s(n, "action_id"),
                    s(n, "trigger_source_id"),
                    s(n, "target_page_id"),
                    "page_navigation",
                ));
            } else {
                diags.push(diagnostic(
                    "navigation",
                    s(n, "action_id"),
                    page,
                    &format!(
                        "navigation kind '{}' is not representable as page_navigation",
                        s(n, "kind")
                    ),
                ));
            }
        }
        for (key, id, reason) in [
            (
                "selections",
                "selection_id",
                "selection contracts are not representable as inter-visual render-plan interactions",
            ),
            (
                "tooltips",
                "tooltip_id",
                "tooltip behaviors are not representable in the render plan",
            ),
            (
                "filters",
                "filter_id",
                "filter condition has no source visual; render-plan interactions require a source->target visual pair",
            ),
        ] {
            for item in array(p, key) {
                diags.push(diagnostic(
                    key.trim_end_matches('s'),
                    s(item, id),
                    page,
                    reason,
                ));
            }
        }
    }
    for c in array(i, "global_filters") {
        diags.push(diagnostic("filter",s(c,"filter_id"),"","global filter condition has no source visual; render-plan interactions require a source->target visual pair"));
    }
}

fn py_repr(text: &str, escapes: &Value) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if escapes.get(c.to_string()).and_then(Value::as_str).is_some() => {
                out.push_str(escapes[c.to_string()].as_str().unwrap_or(""))
            }
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}
