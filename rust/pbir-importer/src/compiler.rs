use crate::Result;
use serde_json::{Map, Value, json};
use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub const SCHEMA_VERSION: &str = "2.1.0";
const ROLES: &[&str] = &[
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
    "detail",
    "path",
    "small_multiple",
    "play",
    "min",
    "max",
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

const MAX_COMPILE_VISITS: usize = 10_000_000;
const MAX_COMPILE_DEPTH: usize = 64;

struct CompileBudget {
    remaining: usize,
    exhausted: bool,
}

impl CompileBudget {
    fn visit(&mut self, depth: usize) -> Result<()> {
        if depth > MAX_COMPILE_DEPTH || self.remaining == 0 {
            self.exhausted = true;
            return Err(
                "experimental compiler resource limit exceeded (depth 64, visits 100000)".into(),
            );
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
    metrics: HashMap<&'a str, &'a Value>,
    parameters: HashSet<&'a str>,
    fields: HashMap<&'a str, Option<(&'a str, &'a str)>>,
    qualified_fields: HashMap<(&'a str, &'a str), Option<(&'a str, &'a str)>>,
    entity_name_lengths: HashSet<usize>,
    expressions: HashMap<(&'a str, &'a str), &'a Value>,
}

impl<'a> ModelLookup<'a> {
    fn new(model: &'a Value) -> Self {
        let mut lookup = Self {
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
            .ok_or_else(|| format!("field {} is missing or ambiguous", py_repr(name)).into())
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
pub fn resolve_entity_field(model: &Value, name: &str) -> Result<(String, String)> {
    let matches: Vec<_> = array(model, "entities")
        .iter()
        .flat_map(|e| {
            array(e, "fields")
                .iter()
                .map(move |f| (s(e, "name"), s(f, "name")))
        })
        .filter(|(e, f)| name == *f || name == format!("{e}.{f}"))
        .collect();
    if matches.len() != 1 {
        return Err(format!("field {} is missing or ambiguous", py_repr(name)).into());
    }
    Ok((matches[0].0.into(), matches[0].1.into()))
}
fn walk_resolve(
    lookup: &ModelLookup<'_>,
    node: &Value,
    seen: &BTreeSet<String>,
    sources: &mut BTreeSet<String>,
    budget: &mut CompileBudget,
    depth: usize,
) -> Result<()> {
    budget.visit(depth)?;
    match s(node, "kind") {
        "field_ref" => {
            let name = if !s(node, "entity").is_empty() {
                format!("{}.{}", s(node, "entity"), s(node, "name"))
            } else {
                s(node, "name").into()
            };
            budget.visit(depth + 1)?;
            resolve_field(lookup, &name, seen, sources, budget, depth + 1)?;
        }
        "measure_ref" => {
            let name = s(node, "name");
            if !lookup.metrics.contains_key(name) {
                return Err(format!("unknown metric {}", py_repr(name)).into());
            }
            resolve(lookup, name, seen, sources, budget, depth + 1)?;
        }
        "lod" | "window" | "opaque" => {
            return Err("expression kind outside experimental compiler scope".into());
        }
        _ => {}
    }
    for child in array(node, "children") {
        walk_resolve(lookup, child, seen, sources, budget, depth + 1)?;
    }
    Ok(())
}
fn resolve(
    lookup: &ModelLookup<'_>,
    name: &str,
    seen: &BTreeSet<String>,
    sources: &mut BTreeSet<String>,
    budget: &mut CompileBudget,
    depth: usize,
) -> Result<Value> {
    budget.visit(depth)?;
    if let Some(metric) = lookup.metrics.get(name) {
        if seen.contains(name) {
            return Err("cyclic metric dependency".into());
        }
        let mut seen = seen.clone();
        seen.insert(name.into());
        walk_resolve(
            lookup,
            &metric["expression"],
            &seen,
            sources,
            budget,
            depth + 1,
        )?;
        return Ok(expr("measure_ref", name, ""));
    }
    if lookup.parameters.contains(name) {
        return Ok(expr("parameter_ref", name, ""));
    }
    resolve_field(lookup, name, seen, sources, budget, depth)
}
fn resolve_field(
    lookup: &ModelLookup<'_>,
    name: &str,
    seen: &BTreeSet<String>,
    sources: &mut BTreeSet<String>,
    budget: &mut CompileBudget,
    depth: usize,
) -> Result<Value> {
    let (entity, field) = lookup.field(name)?;
    if let Some(expression) = lookup
        .expressions
        .get(&(entity.as_str(), field.as_str()))
        .filter(|expression| !expression.is_null())
    {
        let identity = format!("field:{entity}.{field}");
        if seen.contains(&identity) {
            return Err("cyclic calculated field dependency".into());
        }
        let mut seen = seen.clone();
        seen.insert(identity);
        walk_resolve(lookup, expression, &seen, sources, budget, depth + 1)?;
    }
    sources.insert(entity.clone());
    Ok(expr("field_ref", &field, &entity))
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
            let metric = lookup
                .metrics
                .get(s(node, "name"))
                .ok_or_else(|| format!("unknown metric {}", py_repr(s(node, "name"))))?;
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

#[derive(Default)]
struct SemanticScopes {
    targets: BTreeMap<String, BTreeSet<String>>,
    has_unicode_aliases: bool,
}

fn semantic_filter_scopes(presentation: &Value) -> SemanticScopes {
    let mut scopes = SemanticScopes::default();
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
            if !value.is_ascii() {
                scopes.has_unicode_aliases = true;
                continue;
            }
            if value.is_empty() {
                continue;
            }
            let alias = value.to_ascii_lowercase();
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
            if id.is_ascii() {
                scopes
                    .targets
                    .entry(format!("visual:{}", id.to_ascii_lowercase()))
                    .or_default()
                    .insert(id.into());
            } else {
                scopes.has_unicode_aliases = true;
            }
        }
    }
    scopes
}

fn py_strip(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

fn semantic_filter_applies(filter: &Value, visual: &str, scopes: &SemanticScopes) -> Result<bool> {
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
        if !token.is_ascii() {
            return Err(
                "non-ASCII semantic filter scopes are outside experimental compiler scope".into(),
            );
        }
        let mut scope = token.to_ascii_lowercase();
        if scope.is_empty() {
            return Err(format!("filter {} has an empty scope", py_repr(s(filter, "name"))).into());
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
    if scopes.has_unicode_aliases
        && normalized
            .iter()
            .any(|s| !matches!(s.as_str(), "report" | "workbook"))
    {
        return Err(
            "Unicode semantic scope aliases are outside experimental compiler scope".into(),
        );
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
            .map(|s| py_repr(s))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "filter {} has unknown scope(s): [{unknown}]",
            py_repr(s(filter, "name"))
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

fn semantic_predicate(op: &str, expression: Value, values: &[Value]) -> Result<Value> {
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
            .map(|s| py_repr(s))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!("op no permitido: {}; allowlist=[{allowed}]", py_repr(op)).into());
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

fn sort_projection_name(expression: &Value) -> &str {
    match s(expression, "kind") {
        "field_ref" | "measure_ref" => s(expression, "name"),
        _ => "",
    }
}

fn query(
    model: &Value,
    lookup: &ModelLookup<'_>,
    visual: &Value,
    page: &str,
    interaction: Option<&Value>,
    semantic_scopes: &SemanticScopes,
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
    let mut sort_by = Vec::new();
    let mut sorted_expressions = HashSet::new();
    let mut read = BTreeSet::new();
    for binding in array(visual, "bindings") {
        let direction = match binding.get("sort_order") {
            None | Some(Value::Null) => None,
            Some(value) if matches!(value.as_str(), Some("asc" | "desc")) => value.as_str(),
            _ => return Err("binding sort_order must be asc or desc".into()),
        };
        let role = s(binding, "role");
        if !ROLES.contains(&role) {
            if direction.is_some() {
                return Err("sort requires a supported binding role".into());
            }
            continue;
        }
        let mut expression = resolve(
            lookup,
            s(binding, "field_name"),
            &BTreeSet::new(),
            &mut read,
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
            if direction.is_some() {
                return Err("sort requires a projected field or measure, not a parameter".into());
            }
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
        if let Some(direction) = direction {
            if !sorted_expressions.insert(serde_json::to_string(&expression)?) {
                return Err("duplicate binding sort key".into());
            }
            sort_by.push(json!({"expression":expression,"direction":direction}));
        }
        projections.insert(alias, expression);
        add_role(&mut roles, role, &reference);
    }
    if projections.is_empty() {
        return Ok((roles, Value::Null));
    }
    if !sort_by.is_empty() {
        let mut sort_projections = HashMap::new();
        for expression in projections.values() {
            sort_projections
                .entry(sort_projection_name(expression))
                .and_modify(|previous| {
                    if *previous != Some(expression) {
                        *previous = None;
                    }
                })
                .or_insert(Some(expression));
        }
        for key in &sort_by {
            if sort_projections.get(sort_projection_name(&key["expression"]))
                != Some(&Some(&key["expression"]))
            {
                return Err("sort expression has ambiguous projected runtime identity".into());
            }
        }
    }
    let mut sources = read.clone();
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
                    py_repr(s(filter, "name")),
                    py_repr(kind)
                )
                .into());
            }
        };
        if aggregated(lookup, &target, &BTreeSet::new(), budget, 0)? {
            return Err(format!("filter {} requires an aggregate predicate; row filters cannot represent it exactly", py_repr(s(filter,"name"))).into());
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
                "greater_than_or_equals" => "gte",
                "less_than_or_equals" => "lte",
                op @ ("is_not_null" | "relative_date" | "in" | "not_in" | "between"
                | "contains" | "not_contains" | "starts_with" | "not_starts_with"
                | "ends_with" | "not_ends_with") => op,
                op => {
                    return Err(format!(
                        "filter operator {} has no exact query translation",
                        py_repr(op)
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
            filters.push(semantic_predicate(op, expression, values)?);
        }
    }
    if sources.is_empty() && array(model, "entities").len() == 1 {
        sources.insert(s(&model["entities"][0], "name").into());
    }
    let limit = &visual["properties"]["query_limit"];
    if !limit.is_null() && limit.as_u64().is_none() {
        return Err("query_limit must be a non-negative integer".into());
    }
    let aggregate_flags: Vec<_> = projections
        .values()
        .map(|v| aggregated(lookup, v, &BTreeSet::new(), budget, 0))
        .collect::<Result<_>>()?;
    let mut facts = Vec::new();
    let source = match dataviz_render_plan::query_source(&sources, &model["lookups"]) {
        Some(source) => source,
        None if aggregate_flags.contains(&true) => {
            let mut groups = BTreeSet::new();
            for (expression, _) in projections
                .values()
                .zip(&aggregate_flags)
                .filter(|(_, aggregated)| !**aggregated)
            {
                walk_resolve(lookup, expression, &BTreeSet::new(), &mut groups, budget, 0)?;
            }
            facts = dataviz_render_plan::query_facts(&read, &groups, &model["lookups"])?;
            facts[0].as_str()
        }
        None => return Err("visual query requires exactly one unambiguous entity; cross-source joins are not inferred".into()),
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
    let mut query = json!({"from_datasource":source,"select":select,"group_by":group_by,"filters":filters,"sort_by":sort_by,"limit":limit,"parameters":{},"selections":[]});
    if !facts.is_empty() {
        query["facts"] = json!(facts);
    }
    Ok((
        roles,
        dataviz_render_plan::initial_window(query, visual["properties"].get("data_reduction")),
    ))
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
        | "percent_stacked_area"
        | "multi_row_card"
        | "shape"
        | "circle_view"
        | "density"
        | "radar"
        | "sankey"
        | "word_cloud"
        | "sunburst"
        | "polygon"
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
    "percent_stacked_area",
    "multi_row_card",
    "shape",
    "circle_view",
    "density",
    "radar",
    "sankey",
    "word_cloud",
    "sunburst",
    "polygon",
    "stacked_area",
    "stacked_bar",
    "stacked_column",
    "table",
    "treemap",
    "waterfall",
    "map",
    "gauge",
    "funnel",
];
fn visual_format<'a>(lookup: &ModelLookup<'_>, v: &'a Value, kind: &str) -> Option<&'a str> {
    let bindings = array(v, "bindings");
    if kind == "key_influencers" {
        return bindings
            .iter()
            .find(|b| s(b, "role") == "value")
            .map(|b| s(b, "format_string"))
            .filter(|f| !f.is_empty());
    }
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
    origin: &str,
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
    if !["unknown", "power_bi", "tableau"].contains(&origin) {
        return Err("unsupported origin".into());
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
        let lookup = LazyCell::new(|| ModelLookup::new(model));
        let semantic_scopes = if array(model, "filters").is_empty() {
            SemanticScopes::default()
        } else {
            semantic_filter_scopes(presentation)
        };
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
                if !v["properties"]["custom_visual_spec"].is_null() {
                    return Err(
                        "custom visual specifications are outside experimental compiler scope"
                            .into(),
                    );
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
                let (roles, query) = match query(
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
                let kind = intent_kind(s(v, "intent"));
                dataviz_render_plan::validate_display(v).map_err(|e| e.to_string())?;
                let mut compiled_visual =
                    visual(name, kind, roles, page_id, s(v, "title"), geometry, query);
                for key in ["shape", "map_style"] {
                    if let Some(value) = v["properties"].get(key) {
                        compiled_visual[key] = value.clone();
                    }
                }
                dataviz_render_plan::apply_display(&mut compiled_visual, &v["properties"]);
                if kind == "shape" {
                    compiled_visual["liveness_policy"] = json!("decorative");
                }
                if let Some(format) = visual_format(&lookup, v, kind) {
                    compiled_visual["format_string"] = json!(format);
                }
                let formats = dataviz_render_plan::role_formats(v, |name| {
                    lookup.metrics.contains_key(name).then_some("")
                });
                if !formats.is_empty() {
                    compiled_visual["role_formats"] = formats.into();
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
    Ok(
        json!({"schema_version":"1.0.0","destination":"dataviz_render","origin":origin,"source_model":model["name"],"source_schema_version":model["schema_version"],"body":body}),
    )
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

struct PbirModelIdentity<'a> {
    columns: HashMap<&'a str, Vec<(&'a str, String)>>,
    measures: HashMap<&'a str, Vec<&'a str>>,
    metric_counts: HashMap<String, usize>,
    parameter_names: HashSet<String>,
    tokens: crate::FieldTokens<'a>,
    shadows: HashSet<String>,
    field_formats: HashMap<(&'a str, &'a str), &'a str>,
}

impl PbirModelIdentity<'_> {
    fn validate(&self, kind: &str, entity: &str, name: &str) -> Result<()> {
        match kind {
            "Column" => {
                let columns: Vec<_> = self
                    .columns
                    .get(name)
                    .into_iter()
                    .flatten()
                    .filter(|(owner, _)| *owner == entity)
                    .collect();
                if columns.len() != 1
                    || !matches!(columns[0].1.as_str(), "" | "none" | "donotsummarize")
                {
                    return Err(
                        "Unsupported PBIR projection: ambiguous or implicit measure column".into(),
                    );
                }
                self.tokens.binding(entity, name, &self.shadows)?;
            }
            _ => {
                let measures = self.measures.get(name).map_or(&[][..], Vec::as_slice);
                if measures.len() != 1
                    || measures[0] != entity
                    || self.metric_counts.get(name) != Some(&1)
                {
                    return Err("Unsupported PBIR projection: missing or ambiguous measure".into());
                }
            }
        }
        Ok(())
    }
}

fn pbir_projection_role(bucket: &str) -> Option<&'static str> {
    Some(match bucket {
        "category" | "axis" | "x" | "trendline" => "x_axis",
        "y" => "y_axis",
        "values" | "value" | "data" | "indicator" => "value",
        "series" => "series",
        "legend" | "color" | "colorsaturation" | "saturation" => "color",
        "tooltips" | "tooltip" => "tooltip",
        "size" | "radius" => "size",
        "rows" => "row",
        "columns" => "column",
        _ => return None,
    })
}

fn pbir_field_identity(field: &Value) -> Result<(&str, &str, &str)> {
    let field = field
        .as_object()
        .ok_or("Unsupported PBIR projection field")?;
    let mut fields = field.iter();
    let Some((kind, expression)) = fields.next() else {
        return Err("Unsupported PBIR projection field".into());
    };
    if fields.next().is_some() {
        return Err("Unsupported PBIR projection field".into());
    }
    if kind == "GroupRef" {
        return Err(
            "PBIR GroupRef grouping columns are unavailable in the compiler bridge; calculated grouping expressions are not lowered"
                .into(),
        );
    }
    if !matches!(kind.as_str(), "Column" | "Measure") || !expression.is_object() {
        return Err("Unsupported PBIR projection expression; requires Column or Measure".into());
    }
    let body = expression
        .as_object()
        .filter(|body| {
            body.len() == 2 && body.contains_key("Property") && body.contains_key("Expression")
        })
        .ok_or("Unsupported PBIR projection identity")?;
    let entity = body
        .get("Expression")
        .and_then(Value::as_object)
        .filter(|expression| expression.len() == 1)
        .and_then(|expression| expression.get("SourceRef"))
        .and_then(Value::as_object)
        .filter(|source| source.len() == 1)
        .and_then(|source| source.get("Entity"))
        .and_then(Value::as_str)
        .filter(|entity| !entity.is_empty());
    let name = expression
        .get("Property")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty());
    let (Some(entity), Some(name)) = (entity, name) else {
        return Err("Unsupported PBIR projection identity".into());
    };
    Ok((kind, entity, name))
}

struct PbirBindings {
    bindings: Vec<Value>,
    references: Vec<(String, String)>,
}

fn pbir_bindings(
    state: &Value,
    sort_definition: &Value,
    identity: &PbirModelIdentity<'_>,
    visual_name: &str,
    swap_axes: bool,
) -> Result<PbirBindings> {
    let empty = Map::new();
    let state = if state.is_null() {
        &empty
    } else {
        state
            .as_object()
            .ok_or("PBIR queryState must be an object")?
    };
    let mut roles: Vec<(String, String, &Value)> = Vec::new();
    let mut references: HashSet<String> = HashSet::new();
    let mut bound_fields = HashMap::new();
    for (bucket, container) in state {
        let lowered = bucket.to_lowercase();
        let mut role = pbir_projection_role(&lowered)
            .ok_or_else(|| format!("unsupported PBIR projection role {}", py_repr(bucket)))?;
        if swap_axes {
            role = match lowered.as_str() {
                "category" | "axis" => "y_axis",
                "y" => "x_axis",
                _ => role,
            };
        }
        let projections = container
            .as_object()
            .and_then(|bucket| bucket.get("projections"))
            .and_then(Value::as_array)
            .ok_or("Unsupported PBIR projection bucket")?;
        for projection in projections {
            let source_field = &projection["field"];
            let (kind, entity, name) = pbir_field_identity(source_field)?;
            identity.validate(kind, entity, name)?;
            let reference = if kind == "Measure" {
                format!("measure:{name}")
            } else {
                format!(
                    "field:{}",
                    identity.tokens.binding(entity, name, &identity.shadows)?
                )
            };
            if !references.insert(reference.clone()) {
                continue;
            }
            if roles.iter().any(|(key, _, _)| key == role) {
                return Err(format!(
                    "repeated PBIR projection channel {role} would be dropped by the neutral presentation contract; rejecting"
                )
                .into());
            }
            bound_fields.insert((kind, entity, name), roles.len());
            roles.push((role.to_owned(), reference, source_field));
        }
    }
    let mut bindings: Vec<_> = roles
        .iter()
        .enumerate()
        .map(|(index, (role, reference, field))| {
            let mut binding = json!({
                "binding_id": format!("{visual_name}::{role}_{index}"),
                "field_name": reference.split_once(':').map_or(reference.as_str(), |(_, name)| name),
                "role": role,
            });
            if let Ok(("Column", entity, name)) = pbir_field_identity(field)
                && let Some(format) = identity.field_formats.get(&(entity, name))
                && !format.is_empty()
            {
                binding["format_string"] = json!(format);
            }
            binding
        })
        .collect();
    let references: Vec<(String, String)> = roles
        .iter()
        .map(|(role, reference, _)| (role.clone(), reference.clone()))
        .collect();
    if !sort_definition.is_null() {
        let sorts = sort_definition
            .as_object()
            .and_then(|definition| definition.get("sort"))
            .and_then(Value::as_array)
            .ok_or("PBIR sortDefinition must contain a sort array")?;
        let mut priorities = vec![sorts.len(); bindings.len()];
        for (priority, sort) in sorts.iter().enumerate() {
            let direction = match s(sort, "direction") {
                "Ascending" => "asc",
                "Descending" => "desc",
                _ => return Err("unsupported PBIR sort direction".into()),
            };
            let field_identity = pbir_field_identity(&sort["field"])
                .map_err(|error| format!("unsupported PBIR sort field: {error}"))?;
            let index = bound_fields
                .get(&field_identity)
                .copied()
                .filter(|index| *roles[*index].2 == sort["field"])
                .ok_or("unsupported or unbound PBIR sort field; requires a bound physical Column or Measure")?;
            if priorities[index] != sorts.len() {
                return Err("duplicate PBIR sort key".into());
            }
            priorities[index] = priority;
            bindings[index]["sort_order"] = json!(direction);
        }
        let mut prioritized: Vec<_> = bindings.into_iter().zip(priorities).collect();
        prioritized.sort_by_key(|(_, priority)| *priority);
        bindings = prioritized
            .into_iter()
            .map(|(binding, _)| binding)
            .collect();
    }
    Ok(PbirBindings {
        bindings,
        references,
    })
}

fn reject_imported_filters(root: &Value) -> Result<()> {
    let mut budget = CompileBudget {
        remaining: MAX_COMPILE_VISITS,
        exhausted: false,
    };
    let mut pending = vec![(root, 0)];
    while let Some((node, depth)) = pending.pop() {
        budget.visit(depth)?;
        if node["kind"] == "filter" {
            return Err("source filter nodes are outside the experimental bridge".into());
        }
        for payload in [node, &node["raw_payload"], &node["raw_payload"]["visual"]] {
            let config = payload.get("filterConfig");
            if config.is_some_and(|value| !value.is_object()) {
                return Err("filterConfig must be an object".into());
            }
            for filters in [
                payload.get("filters"),
                config.and_then(|value| value.get("filters")),
            ]
            .into_iter()
            .flatten()
            {
                if !filters.as_array().is_some_and(Vec::is_empty) {
                    return Err("presentation filters are outside the experimental bridge".into());
                }
            }
        }
        pending.extend(
            array(node, "children")
                .iter()
                .map(|child| (child, depth + 1)),
        );
    }
    Ok(())
}

pub fn compile_imported(ast: &Value) -> Result<Value> {
    if ast["origin_kind"] != "power_bi" || ast["schema_version"] != "2.0.0" {
        return Err("expected Power BI SourceAST 2.0.0".into());
    }
    reject_imported_filters(&ast["root"])?;
    let mut entities = Vec::new();
    let mut metrics = Vec::new();
    let mut parameters = Vec::new();
    let mut identity = PbirModelIdentity {
        columns: HashMap::new(),
        measures: HashMap::new(),
        metric_counts: HashMap::new(),
        parameter_names: HashSet::new(),
        tokens: crate::FieldTokens::new(std::iter::empty()),
        shadows: HashSet::new(),
        field_formats: HashMap::new(),
    };
    let roots = array(&ast["root"], "children");
    let model_root = roots
        .iter()
        .find(|n| n["origin_tag"] == "semantic_model")
        .ok_or("missing semantic model")?;
    for n in array(model_root, "children") {
        match s(n, "origin_tag") {
            "table" => {
                let entity = s(n, "name");
                let mut fields = Vec::new();
                for c in array(n, "children") {
                    match s(c, "origin_tag") {
                        "column" => {
                            fields.push(json!({"name":c["name"],"hidden":c["attributes"]["is_hidden"] == true}));
                            let format = s(&c["attributes"], "format_string");
                            identity.field_formats.insert(
                                (entity, s(c, "name")),
                                if format.is_empty() {
                                    s(&c["raw_payload"]["properties"], "formatString")
                                } else {
                                    format
                                },
                            );
                            identity
                                .columns
                                .entry(s(c, "name"))
                                .or_default()
                                .push((entity, s(&c["attributes"], "summarize_by").to_lowercase()));
                            let agg = s(&c["attributes"], "summarize_by");
                            if !agg.is_empty() && agg != "none" {
                                if !AGGS.contains(&agg) {
                                    return Err("unsupported implicit aggregation".into());
                                }
                                let mut e = expr("agg", agg, "");
                                e["children"] = json!([expr("field_ref", s(c, "name"), entity)]);
                                metrics.push(json!({"name":c["name"],"expression":e}));
                                *identity
                                    .metric_counts
                                    .entry(s(c, "name").to_owned())
                                    .or_default() += 1;
                            }
                        }
                        "measure" => {
                            let raw = s(&c["attributes"], "expression");
                            let (func, body) = raw
                                .split_once('(')
                                .ok_or("DAX outside experimental aggregate subset")?;
                            let func = func.trim().to_lowercase();
                            if !AGGS.contains(&func.as_str()) {
                                return Err("DAX outside experimental aggregate subset".into());
                            }
                            let body = body
                                .trim()
                                .strip_suffix(')')
                                .ok_or("invalid aggregate")?
                                .trim();
                            let (table, field) =
                                body.split_once('[').ok_or("expected qualified DAX field")?;
                            let field = field.strip_suffix(']').ok_or("invalid DAX field")?;
                            let mut e = expr("agg", &func, "");
                            e["children"] =
                                json!([expr("field_ref", field, table.trim().trim_matches('\''))]);
                            metrics.push(json!({"name":c["name"],"expression":e,"format_string":s(&c["attributes"], "format_string")}));
                            identity
                                .measures
                                .entry(s(c, "name"))
                                .or_default()
                                .push(entity);
                            *identity
                                .metric_counts
                                .entry(s(c, "name").to_owned())
                                .or_default() += 1;
                        }
                        "partition" => {}
                        _ => return Err("unsupported semantic node in compiler bridge".into()),
                    }
                }
                entities.push(json!({"name":entity,"fields":fields}));
            }
            "expression" => {
                parameters.push(json!({"name":n["name"]}));
                identity.parameter_names.insert(s(n, "name").to_owned());
            }
            "relationship" => {}
            _ => return Err("unsupported semantic node in compiler bridge".into()),
        }
    }
    identity.tokens = crate::FieldTokens::new(
        identity
            .columns
            .iter()
            .flat_map(|(name, columns)| columns.iter().map(move |(entity, _)| (*entity, *name))),
    );
    identity.shadows = identity
        .metric_counts
        .keys()
        .chain(&identity.parameter_names)
        .cloned()
        .collect();
    let model = json!({"schema_version":"2.0.0","name":ast["root"]["name"],"entities":entities,"metrics":metrics,"parameters":parameters});
    let metric_formats: HashMap<_, _> = array(&model, "metrics")
        .iter()
        .filter(|metric| !s(metric, "format_string").is_empty())
        .map(|metric| (s(metric, "name"), s(metric, "format_string")))
        .collect();
    let report = roots
        .iter()
        .find(|n| n["origin_tag"] == "report")
        .ok_or("missing report")?;
    let mut pages = Vec::new();
    for p in array(report, "children")
        .iter()
        .filter(|n| n["kind"] == "page")
    {
        let id = s(&p["attributes"], "page_id");
        let mut visuals = Vec::new();
        for v in array(p, "children") {
            if v["kind"] != "visual" {
                return Err("unsupported page node in compiler bridge".into());
            }
            let raw = &v["raw_payload"];
            if let Some(config) = raw.get("config")
                && raw
                    .as_object()
                    .map(crate::presentation::projection_config)
                    .transpose()?
                    .flatten()
                    .as_ref()
                    != Some(config)
            {
                return Err(
                    "legacy config visuals are outside the experimental bridge; pass neutral IR to compiler::compile"
                        .into(),
                );
            }
            let intent = match s(&v["attributes"], "visual_type") {
                "clusteredBarChart" | "barChart" => "bar",
                "clusteredColumnChart" | "columnChart" => "column",
                "card" | "cardVisual" | "kpi" => "kpi_card",
                "lineChart" => "line",
                "tableEx" => "table",
                _ => return Err("visual type outside experimental bridge scope".into()),
            };
            let visual_name = format!("{id}::{}", s(&v["attributes"], "visual_id"));
            let PbirBindings {
                mut bindings,
                references,
            } = pbir_bindings(
                &raw["visual"]["query"]["queryState"],
                &raw["visual"]["query"]["sortDefinition"],
                &identity,
                &visual_name,
                intent == "bar",
            )?;
            for binding in &mut bindings {
                if let Some(format) = metric_formats.get(s(binding, "field_name")) {
                    binding["format_string"] = json!(format);
                }
            }
            let pos = &raw["position"];
            let coordinate = |value: &Value| -> Result<f64> {
                if !value.is_number() {
                    return Ok(0.0);
                }
                value.as_f64().ok_or_else(|| {
                    "visual position is not representable as a finite coordinate".into()
                })
            };
            let z = coordinate(&pos["z"])?;
            if z < i64::MIN as f64 || z >= -(i64::MIN as f64) {
                return Err("visual z is outside the z_index integer range".into());
            }
            let mut geometry = json!({"layout_mode":"tiled","z_index":(z as i64).max(0)});
            for k in ["x", "y", "width", "height"] {
                geometry[k] = json!(coordinate(&pos[k])?);
            }
            let properties = dataviz_render_plan::data_reduction(
                s(&v["attributes"], "visual_type"),
                &references,
                &[],
                None,
                bindings
                    .iter()
                    .any(|binding| binding.get("sort_order").is_some()),
            );
            visuals.push(json!({"visual_id":visual_name,"intent":intent,"title":v["name"],"geometry":geometry,"bindings":bindings,"properties":properties,"is_visible":true}));
        }
        pages.push(json!({"page_id":id,"visuals":visuals}));
    }
    compile(
        &model,
        Some(&json!({"pages":pages})),
        Some(&json!({"pages":[],"global_filters":[]})),
        "power_bi",
    )
}

fn py_repr(text: &str) -> String {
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
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}
