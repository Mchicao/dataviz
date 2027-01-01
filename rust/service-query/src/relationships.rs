use crate::{
    DatasetManifest,
    errors::*,
    model::*,
    rls::{self, Access},
    sql::{Bindings, Sql, ident},
};
use dataviz_dataset_snapshot::{PhysicalField, PhysicalType as T};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) mod along;
pub(crate) mod blend;
pub(crate) mod lookup;
pub(crate) mod merge;

pub(crate) fn references_shadow(
    q: &QuerySpec,
    model: &SemanticModel,
    manifest: &DatasetManifest,
) -> bool {
    let Some(entity) = model.entity(&q.from_datasource) else {
        return false;
    };
    let calculated = entity
        .fields
        .iter()
        .filter_map(|f| f.expression.as_ref().map(|e| (f.name.as_str(), e)))
        .collect::<BTreeMap<_, _>>();
    if calculated.is_empty() {
        return false;
    }
    let fold = |name: &str| {
        dataviz_query_runtime::text::python_casefold(name).unwrap_or_else(|| name.to_lowercase())
    };
    let columns = manifest
        .schema
        .iter()
        .map(|f| fold(&f.name))
        .collect::<BTreeSet<_>>();
    let shadowed = calculated
        .keys()
        .map(|n| fold(n))
        .filter(|n| columns.contains(n))
        .collect::<BTreeSet<_>>();
    if shadowed.is_empty() {
        return false;
    }
    if q.select.is_empty() {
        return true;
    }
    let mut pending = q
        .select
        .iter()
        .map(|s| &s.expression)
        .chain(q.filters.iter().chain(&q.selections).map(|p| &p.expression))
        .chain(&q.group_by)
        .chain(q.sort_by.iter().map(|s| &s.expression))
        .collect::<Vec<_>>();
    let mut expanded = BTreeSet::new();
    while let Some(e) = pending.pop() {
        pending.extend(&e.children);
        if e.kind == "field_ref" && (e.entity.is_empty() || e.entity == entity.name) {
            if shadowed.contains(&fold(&e.name)) {
                return true;
            }
            if expanded.insert((&e.kind, &e.name))
                && let Some(expr) = calculated.get(e.name.as_str())
            {
                pending.push(*expr)
            }
        } else if e.kind == "measure_ref"
            && expanded.insert((&e.kind, &e.name))
            && let Some(metric) = model.metrics.iter().find(|m| m.name == e.name)
        {
            pending.push(&metric.expression)
        }
    }
    false
}

#[derive(Clone)]
pub(crate) struct Step {
    pub parent: usize,
    child: usize,
    parent_keys: Vec<String>,
    child_keys: Vec<String>,
    parent_unique: bool,
    child_unique: bool,
    semi: bool,
    expands: bool,
    required: bool,
    date_part: bool,
    single: bool,
}
impl Step {
    fn integer_owner(&self, left: &str, right: &str) -> Option<usize> {
        if self.date_part
            || !self.single
            || self.semi
            || !self.child_unique
            || self.parent_keys.len() != 1
        {
            return None;
        }
        match (left, right) {
            ("integer", "string") => Some(self.parent),
            ("string", "integer") => Some(self.child),
            _ => None,
        }
    }
}
#[derive(Clone)]
pub(crate) struct Plan {
    pub query: QuerySpec,
    pub owners: Vec<String>,
    pub steps: Vec<Step>,
    pub detached: BTreeSet<usize>,
    pub having: Vec<Predicate>,
    pub context: bool,
    pub aliases: BTreeMap<(String, String), String>,
    pub blends: Vec<blend::Blend>,
    pub views: Vec<usize>,
    pub parts: Vec<merge::Part>,
    pub counted: BTreeSet<usize>,
    pub along: Option<along::Along>,
}
impl Plan {
    pub fn standalone(&self, owner: usize) -> bool {
        standalone(&self.steps, owner)
    }
    pub fn owner(&self, a: &str) -> Option<usize> {
        self.aliases
            .iter()
            .find(|(_, v)| v.as_str() == a)
            .and_then(|((owner, _), _)| self.owners.iter().position(|v| v == owner))
    }
    fn looked_up(&self, owner: usize) -> bool {
        let one = |s: &Step| s.child == owner && s.single && s.child_unique;
        owner == 0
            || self
                .steps
                .iter()
                .any(|s| one(s) && self.looked_up(s.parent))
    }
    pub fn calendar(&self, m: &SemanticModel, a: &str) -> bool {
        self.steps.iter().any(|s| {
            let table = &self.owners[s.child];
            let is_read = |f: &Field| {
                self.aliases
                    .get(&(table.clone(), f.physical().into()))
                    .is_some_and(|v| v == a)
            };
            let is_marked = |f: &Field| {
                f.is_key && matches!(f.data_type.as_str(), "date" | "datetime") && is_read(f)
            };
            self.looked_up(s.parent)
                && s.single
                && s.child_unique
                && (s.child_keys.len() == 1
                    && m.field(table, &s.child_keys[0]).is_some_and(is_read)
                    || m.entity(table)
                        .is_some_and(|table| table.fields.iter().any(is_marked)))
        })
    }
}
pub fn queried_entities(model: &SemanticModel, query: &QuerySpec) -> BTreeSet<String> {
    let mut entities = BTreeSet::from([query.from_datasource.clone()]);
    entities.extend(query.facts.iter().cloned());
    let mut expanded = BTreeSet::new();
    let mut pending = query
        .select
        .iter()
        .map(|item| &item.expression)
        .chain(&query.group_by)
        .chain(
            query
                .filters
                .iter()
                .chain(&query.selections)
                .map(|predicate| &predicate.expression),
        )
        .chain(query.sort_by.iter().map(|key| &key.expression))
        .map(|expression| (expression, query.from_datasource.as_str()))
        .collect::<Vec<_>>();
    while let Some((expression, owner)) = pending.pop() {
        let is_set = expression.kind == "set_membership";
        let entity = if is_set || expression.entity.is_empty() {
            owner
        } else {
            &expression.entity
        };
        let field = match expression.kind.as_str() {
            "field_ref" | "lookup_map" => Some(expression.name.as_str()),
            "set_membership" => Some(expression.entity.as_str()),
            _ => None,
        };
        if (field.is_some() || !expression.entity.is_empty()) && model.entity(entity).is_some() {
            entities.insert(entity.to_owned());
        }
        if let Some(name) = field
            && expanded.insert(("field", entity, name))
            && let Some(inner) = model
                .field(entity, name)
                .and_then(|f| f.expression.as_ref())
        {
            pending.push((inner, entity));
        }
        if expression.kind == "measure_ref"
            && let Some(metric) = model.metrics.iter().find(|m| m.name == expression.name)
        {
            let owner = if metric.entity.is_empty() {
                owner
            } else {
                &metric.entity
            };
            if expanded.insert(("measure", owner, expression.name.as_str())) {
                pending.push((&metric.expression, owner));
            }
        }
        pending.extend(expression.children.iter().enumerate().map(|(i, child)| {
            let blended = i == 0 && blend::is_blend(expression);
            (child, if blended { entity } else { owner })
        }));
    }
    loop {
        let known = entities.len();
        for edge in model.relationships.iter().filter(|edge| edge.active) {
            if entities.contains(&edge.from_entity) || entities.contains(&edge.to_entity) {
                entities.insert(edge.from_entity.clone());
                entities.insert(edge.to_entity.clone());
            }
        }
        if known == entities.len() {
            return entities;
        }
    }
}
fn standalone(steps: &[Step], owner: usize) -> bool {
    steps
        .iter()
        .any(|step| step.child == owner && step.single && !step.semi)
        && !steps.iter().any(|step| step.parent == owner)
}
const MAX_NODES: usize = 65_536;
const MAX_DEPTH: usize = 256;

fn members(
    model: &SemanticModel,
    parameters: &BTreeMap<String, Value>,
    set: &str,
) -> Option<Vec<Value>> {
    let chosen = parameters.get(set).or_else(|| {
        model
            .parameters
            .iter()
            .find(|parameter| parameter.name == set)
            .map(|parameter| &parameter.default_value)
    })?;
    chosen.as_array().cloned()
}
fn listed(name: &str, source: Expression, values: impl IntoIterator<Item = Value>) -> Expression {
    let mut children = vec![source];
    children.extend(values.into_iter().map(|value| Expression {
        kind: "literal".into(),
        value,
        ..Default::default()
    }));
    Expression {
        kind: "func".into(),
        name: name.into(),
        children,
        ..Default::default()
    }
}
fn aggregates(e: &Expression) -> bool {
    let mut found = false;
    e.walk(&mut |e| found |= matches!(e.kind.as_str(), "agg" | "lod" | "window" | "modify"));
    found
}
pub(crate) fn with_derived(model: &SemanticModel) -> Option<SemanticModel> {
    let mut derived = BTreeMap::new();
    for entity in &model.entities {
        for field in entity.fields.iter().filter(|f| f.expression.is_some()) {
            let mut budget = MAX_NODES;
            let column = Expression::field(&field.name);
            let none = BTreeMap::new();
            let found = resolve(&column, &entity.name, model, &none, &mut budget, (1, true));
            let Ok(found) = found else {
                continue;
            };
            let mut own = true;
            found.walk(&mut |e| {
                own &= match e.kind.as_str() {
                    "field_ref" => e.entity == entity.name,
                    "literal" | "unary" | "binary" | "func" | "conditional" => true,
                    _ => false,
                };
            });
            if own {
                derived.insert((entity.name.clone(), field.name.clone()), found);
            }
        }
    }
    if derived.is_empty() {
        return None;
    }
    let mut model = model.clone();
    for entity in &mut model.entities {
        for field in &mut entity.fields {
            if derived.contains_key(&(entity.name.clone(), field.name.clone())) {
                field.expression = None;
                field.source_column = None;
            }
        }
    }
    model.derived = derived;
    Some(model)
}
fn resolve(
    e: &Expression,
    owner: &str,
    model: &SemanticModel,
    parameters: &BTreeMap<String, Value>,
    budget: &mut usize,
    (depth, in_row): (usize, bool),
) -> ServiceResult<Expression> {
    if depth > MAX_DEPTH || *budget == 0 {
        return Err(input("Expression AST exceeds query budget."));
    }
    *budget -= 1;
    e.check_distinct()?;
    let entity = if e.entity.is_empty() {
        owner
    } else {
        &e.entity
    };
    if e.kind == "measure_ref" {
        let metric = model
            .metrics
            .iter()
            .find(|m| m.name == e.name)
            .ok_or_else(unsupported)?;
        let row_value = (in_row
            && metric.expression.kind == "agg"
            && !metric.expression.distinct
            && metric.expression.children.len() == 1
            && matches!(
                metric.expression.name.as_str(),
                "sum" | "avg" | "min" | "max" | "median"
            ))
        .then(|| &metric.expression.children[0])
        .filter(|inner| !aggregates(inner));
        let mut resolved = resolve(
            row_value.unwrap_or(&metric.expression),
            if metric.entity.is_empty() {
                owner
            } else {
                &metric.entity
            },
            model,
            parameters,
            budget,
            (depth + 1, in_row),
        )?;
        if !in_row
            && metric.expression.kind == "agg"
            && metric.expression.name == "sum"
            && let [body] = metric.expression.children.as_slice()
            && body.kind == "binary"
            && body.op == "concat"
            && !aggregates(body)
            && crate::fixed::contains(&resolved.children[0], &["agg"])
        {
            return Ok(resolved.children.remove(0));
        }
        return Ok(resolved);
    }
    if e.kind == "field_ref" {
        let field = model.field(entity, &e.name);
        if let Some(expr) = field.and_then(|f| f.expression.as_ref()) {
            return resolve(expr, entity, model, parameters, budget, (depth + 1, true));
        }
        let mut out = Expression::field(field.map_or(e.name.as_str(), Field::physical));
        out.entity = entity.into();
        return Ok(out);
    }
    if e.kind == "func" && matches!(e.name.as_str(), "today" | "now") {
        let now = chrono::Utc::now();
        let (value, data_type) = if e.name == "today" {
            (now.format("%Y-%m-%d"), "date")
        } else {
            (now.format("%Y-%m-%d %H:%M:%S"), "timestamp")
        };
        return Ok(Expression {
            kind: "literal".into(),
            value: Value::String(value.to_string()),
            data_type: data_type.into(),
            ..Default::default()
        });
    }
    if matches!(e.kind.as_str(), "set_membership" | "lookup_map") {
        let is_set = e.kind == "set_membership";
        let source = Expression::field(if is_set { &e.entity } else { &e.name });
        let source = resolve(&source, owner, model, parameters, budget, (depth + 1, true))?;
        let expression = if is_set {
            let values = members(model, parameters, &e.name).ok_or_else(unsupported)?;
            listed("is_listed", source, values)
        } else {
            let entries = e.value.as_object().ok_or_else(unsupported)?;
            let pairs = entries
                .iter()
                .flat_map(|(key, label)| [Value::String(key.clone()), label.clone()]);
            listed("relabel", source, pairs)
        };
        *budget = budget
            .checked_sub(expression.children.len())
            .ok_or_else(|| input("Expression AST exceeds query budget."))?;
        return Ok(expression);
    }
    if e.kind == "modify"
        && matches!(e.name.as_str(), "table_rows" | "average_rows")
        && let Some(key) = row_key(model, &e.entity)
    {
        return keyed_rows(e, key, owner, model, parameters, budget, (depth, in_row));
    }
    let in_row = in_row || e.kind == "agg";
    let mut out = e.clone();
    out.children = e
        .children
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let owner = if i == 0 && blend::is_blend(e) {
                entity
            } else {
                owner
            };
            resolve(c, owner, model, parameters, budget, (depth + 1, in_row))
        })
        .collect::<ServiceResult<_>>()?;
    if out.kind == "modify" && out.name == "among_values" && out.children.len() == 1 {
        insert_key(&mut out)?;
    }
    Ok(out)
}
#[inline(never)]
fn insert_key(among: &mut Expression) -> ServiceResult<()> {
    let mut rows = among.children.first().ok_or_else(unsupported)?;
    while rows.name != "table_rows" {
        rows = rows.children.first().ok_or_else(unsupported)?;
    }
    let key = rows.children.first().ok_or_else(unsupported)?.clone();
    among.children.insert(0, key);
    Ok(())
}
#[inline(never)]
fn keyed_rows(
    e: &Expression,
    key: &str,
    owner: &str,
    model: &SemanticModel,
    parameters: &BTreeMap<String, Value>,
    budget: &mut usize,
    (depth, in_row): (usize, bool),
) -> ServiceResult<Expression> {
    let mut key = Expression::field(key);
    key.entity = e.entity.clone();
    let place = (depth + 1, true);
    let rows = Expression {
        kind: "modify".into(),
        name: "table_rows".into(),
        entity: e.entity.clone(),
        op: e.op.clone(),
        children: vec![resolve(&key, owner, model, parameters, budget, place)?],
        ..Default::default()
    };
    if e.name == "table_rows" {
        return Ok(rows);
    }
    let body = e.children.first().ok_or_else(unsupported)?;
    let place = (depth + 1, in_row);
    let body = resolve(body, owner, model, parameters, budget, place)?;
    let mut out = e.clone();
    out.name = "avg_values".into();
    out.entity.clear();
    out.children = vec![body, rows];
    Ok(out)
}
pub fn row_key<'a>(model: &'a SemanticModel, entity: &str) -> Option<&'a str> {
    let active = model.relationships.iter().filter(|link| link.active);
    let mut keys = active.filter_map(|link| {
        let one = link.cardinality == "one_to_one";
        match (link.from_fields.as_slice(), link.to_fields.as_slice()) {
            (_, [key])
                if link.to_entity == entity && (one || link.cardinality == "many_to_one") =>
            {
                Some(key)
            }
            ([key], _)
                if link.from_entity == entity && (one || link.cardinality == "one_to_many") =>
            {
                Some(key)
            }
            _ => None,
        }
    });
    let key = keys.next()?;
    model
        .field(entity, key)?
        .expression
        .is_none()
        .then_some(key)
}
fn lower(e: &mut Expression, aliases: &mut BTreeMap<(String, String), String>) {
    if e.kind == "field_ref" && !blend::is_column(e) {
        let key = (std::mem::take(&mut e.entity), std::mem::take(&mut e.name));
        let n = aliases.len();
        e.name = aliases
            .entry(key)
            .or_insert_with(|| format!("__lookup_{n}"))
            .clone();
    }
    for c in &mut e.children {
        lower(c, aliases)
    }
}
fn set_members(
    model: &SemanticModel,
    parameters: &BTreeMap<String, Value>,
    base: &str,
    predicate: &Predicate,
) -> Option<Predicate> {
    let target = &predicate.expression;
    let op = match (predicate.op.as_str(), predicate.values.as_slice()) {
        ("eq", [Value::Bool(true)]) => "in",
        ("eq", [Value::Bool(false)]) => "not_in",
        _ => return None,
    };
    let entity = if target.entity.is_empty() {
        base
    } else {
        &target.entity
    };
    let set = if target.kind == "field_ref" {
        model.field(entity, &target.name)?.expression.as_ref()?
    } else {
        target
    };
    if set.kind != "set_membership" {
        return None;
    }
    let values = members(model, parameters, &set.name)?;
    let mut column = Expression::field(&set.entity);
    column.entity = entity.to_owned();
    Some(Predicate {
        context: predicate.context,
        expression: column,
        op: op.into(),
        values,
    })
}
impl Plan {
    pub fn compares_moments(&self) -> bool {
        let mut found = false;
        self.query
            .select
            .iter()
            .map(|s| &s.expression)
            .chain(&self.query.group_by)
            .chain(self.query.filters.iter().map(|p| &p.expression))
            .chain(self.having.iter().map(|p| &p.expression))
            .chain(self.blends.iter().flat_map(|blend| {
                std::iter::once(&blend.body).chain(blend.filters.iter().map(|p| &p.expression))
            }))
            .for_each(|e| {
                e.walk(&mut |e| {
                    found |=
                        e.kind == "literal" && matches!(e.data_type.as_str(), "date" | "timestamp")
                })
            });
        found
    }
}
pub(crate) fn ignore_one_way_filters(model: &SemanticModel, q: &mut QuerySpec) {
    let [flowing, linked] =
        [false, true].map(|two_way| merge::reached(model, &q.from_datasource, false, two_way));
    if !q.facts.is_empty() || flowing.len() == linked.len() {
        return;
    }
    let ignored = |p: &Predicate| {
        let mut reads = false;
        let mut one_way = true;
        p.expression.walk(&mut |e| match e.kind.as_str() {
            "field_ref" => {
                reads = true;
                one_way &= linked.contains(&e.entity)
                    && !flowing.contains(&e.entity)
                    && model.field(&e.entity, &e.name).is_some();
            }
            "literal" | "parameter_ref" | "unary" | "binary" | "func" | "conditional" => {}
            _ => one_way = false,
        });
        reads && one_way
    };
    q.filters.retain(|p| !ignored(p));
    q.selections.retain(|p| !ignored(p));
}
pub(crate) fn plan(model: &SemanticModel, q: QuerySpec) -> ServiceResult<Plan> {
    let none = BTreeSet::new();
    let Some((inner, along)) = along::split(model, &q)? else {
        return plan_across(model, q, &none, &none, true);
    };
    let mut plan = plan_across(model, inner, &none, &none, true)?;
    plan.along = Some(along);
    Ok(plan)
}
fn plan_across(
    model: &SemanticModel,
    mut q: QuerySpec,
    bridged: &BTreeSet<String>,
    foreign: &BTreeSet<String>,
    separable: bool,
) -> ServiceResult<Plan> {
    q.validate()?;
    if !q.facts.is_empty() || merge::switches_links(model, &q) {
        return merge::plan(model, q);
    }
    let given = q.clone();
    ignore_one_way_filters(model, &mut q);
    q.sort_by_outputs();
    q.check_sort_names(model)?;
    let base = q.from_datasource.clone();
    let mut context = false;
    let mut having = Vec::new();
    let mut aliases = BTreeMap::new();
    let mut budget = MAX_NODES;
    let parameters = q.parameters.clone();
    let mut average = false;
    let mut blends = Vec::new();
    let keys = q
        .group_by
        .iter()
        .map(|e| resolve(e, &base, model, &parameters, &mut budget, (1, false)))
        .collect::<ServiceResult<Vec<_>>>()?;
    let mut bind = |e: &mut Expression| -> ServiceResult<()> {
        *e = resolve(e, &base, model, &parameters, &mut budget, (1, false))?;
        e.walk(&mut |n| {
            if n.kind == "modify"
                && matches!(
                    n.name.as_str(),
                    "replace_filter"
                        | "add_filter"
                        | "remove_filter"
                        | "reset_filter"
                        | "selected_filter"
                        | "avg_values"
                        | "sum_values"
                        | "min_values"
                        | "max_values"
                        | "year_to_date"
                        | "selected_value"
                        | "multiple_round"
                        | "in_scope"
                        | "is_filtered"
                        | "is_cross_filtered"
                        | "restore_filter"
                        | "join_values"
                        | "fixed_text"
                        | "rank_values"
                        | "total"
                        | "largest"
                        | "smallest"
                        | "mean"
                        | "rank_listed"
                        | "unavailable"
                        | "average_rows"
                        | "all_selected"
                        | "prior_in_partition"
                        | "rank_desc"
                )
            {
                context = true;
                average |= n.name == "average_rows"
            }
        });
        blend::detach(e, model, &keys, &mut aliases, &mut blends)?;
        lower(e, &mut aliases);
        Ok(())
    };
    for s in &mut q.select {
        s.alias = s.name().to_owned();
        bind(&mut s.expression)?
    }
    for e in &mut q.group_by {
        bind(e)?
    }
    for p in &mut q.selections {
        if p.expression.kind == "measure_ref" {
            return Err(unsupported());
        }
    }
    q.filters.append(&mut q.selections);
    for mut p in std::mem::take(&mut q.filters) {
        if let Some(members) = set_members(model, &q.parameters, &q.from_datasource, &p) {
            p = members;
        }
        let post = matches!(p.expression.kind.as_str(), "measure_ref" | "agg")
            || (p.expression.kind == "modify" && p.expression.name == "rank_desc");
        bind(&mut p.expression)?;
        if post {
            having.push(p)
        } else {
            q.filters.push(p)
        }
    }
    if average {
        for f in &model.entity(&base).ok_or_else(unsupported)?.fields {
            if f.expression.is_none() {
                let n = aliases.len();
                aliases
                    .entry((base.clone(), f.physical().into()))
                    .or_insert_with(|| format!("__lookup_{n}"));
            }
        }
    }
    for p in &model.parameters {
        q.parameters
            .entry(p.name.clone())
            .or_insert_with(|| p.default_value.clone());
    }
    context |= !having.is_empty();
    let mut owners = vec![base.clone()];
    let mut steps = Vec::new();
    let mut detached = BTreeSet::new();
    let mut refs = aliases
        .keys()
        .map(|(e, _)| e.clone())
        .collect::<BTreeSet<_>>();
    if !blends.is_empty() {
        blend::claim_filters(&mut q.filters, &aliases, &mut blends)?;
        refs = blend::direct_owners(&q, &having, &aliases);
    }
    let edges = model
        .relationships
        .iter()
        .filter(|r| r.active)
        .collect::<Vec<_>>();
    let related = edges
        .iter()
        .flat_map(|r| [&r.from_entity, &r.to_entity])
        .collect::<BTreeSet<_>>();
    refs.retain(|owner| !foreign.contains(owner));
    if !edges.is_empty() && (refs.iter().any(|r| r != &base) || !model.rls_intents.is_empty()) {
        let names = model
            .entities
            .iter()
            .map(|e| e.name.clone())
            .chain([base.clone()])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let index = |s: &String| names.binary_search(s).map_err(|_| insecure());
        let links=edges.iter().map(|e|Ok(json!({"source":index(&e.from_entity)?,"target":index(&e.to_entity)?,"cardinality":e.cardinality,"direction":e.direction()}))).collect::<ServiceResult<Vec<_>>>()?;
        let policies = model
            .rls_intents
            .iter()
            .filter(|policy| !rls::is_viewer_only(policy))
            .map(|p| index(&p.entity))
            .collect::<ServiceResult<BTreeSet<_>>>()?;
        let references = refs.iter().map(index).collect::<ServiceResult<Vec<_>>>()?;
        let req = json!({"protocol":1,"op":"plan_lookups","count":names.len(),"base":index(&base)?,"edges":links,"references":references,"policies":policies});
        let encoded = serde_json::to_vec(&req).map_err(|_| unsupported())?;
        let reply: Value =
            serde_json::from_slice(&dataviz_relationship_runtime::execute_bytes(&encoded))
                .map_err(|_| insecure())?;
        if reply["ambiguous"] != false {
            return Err(if model.rls_intents.is_empty() {
                ServiceError::new(
                    "Ambiguous or cyclic active relationship paths are unsupported.",
                    422,
                    "UNSUPPORTED_QUERY",
                )
            } else {
                denied("RLS propagation path is unsupported.")
            });
        }
        for node in reply["nodes"].as_array().ok_or_else(insecure)? {
            if node["selected"] == false {
                continue;
            }
            let idx = |key: &str| node[key].as_u64().map(|v| v as usize).ok_or_else(insecure);
            if idx("depth")? > 8 || steps.len() >= 32 {
                return Err(input("Relationship plan exceeds the lookup join budget."));
            }
            let r = edges.get(idx("edge")?).ok_or_else(insecure)?;
            let name = names.get(idx("child")?).ok_or_else(insecure)?;
            let forward = name == &r.to_entity;
            let (parent_name, left, right) = if forward {
                (&r.from_entity, &r.from_fields, &r.to_fields)
            } else {
                (&r.to_entity, &r.to_fields, &r.from_fields)
            };
            if left.is_empty() || left.len() != right.len() {
                return Err(invalid());
            }
            let parent = owners
                .iter()
                .position(|n| n == parent_name)
                .ok_or_else(insecure)?;
            let child = owners.len();
            owners.push(name.clone());
            let one = r.cardinality == "one_to_one";
            let parent_unique = one
                || r.cardinality
                    == if forward {
                        "one_to_many"
                    } else {
                        "many_to_one"
                    };
            let child_unique = one
                || r.cardinality
                    == if forward {
                        "many_to_one"
                    } else {
                        "one_to_many"
                    };
            let semi = node["semijoin"].as_bool().ok_or_else(insecure)?;
            let required = node["required"].as_bool().ok_or_else(insecure)?;
            let date_part = r.join_key_mode == "date_part";
            let single = r.direction() == "single";
            if date_part && (semi || !single || one || left.len() != 1) {
                return Err(unsupported());
            }
            steps.push(Step {
                parent,
                child,
                parent_keys: left.clone(),
                child_keys: right.clone(),
                parent_unique,
                child_unique,
                semi,
                expands: semi && bridged.contains(name),
                required,
                date_part,
                single,
            });
        }
    }
    if separable && !q.measures().is_empty() {
        let owned = |read: BTreeSet<String>| -> BTreeSet<usize> {
            aliases
                .iter()
                .filter(|(_, alias)| read.contains(*alias))
                .filter_map(|((owner, _), _)| owners.iter().position(|name| name == owner))
                .collect()
        };
        let shown = owned(q.group_by.iter().flat_map(Expression::fields).collect());
        let limited = q.filters.iter().flat_map(|p| p.expression.fields());
        let limited = model
            .rls_intents
            .is_empty()
            .then(|| owned(limited.collect()));
        spread(&mut steps, shown, limited);
        let changes = |e: &Expression| merge::changes_filters(e);
        if steps.iter().any(|step| step.expands)
            && (q.select.iter().any(|item| changes(&item.expression))
                || having.iter().any(|p| changes(&p.expression)))
        {
            return Err(ServiceError::new(
                "This grouping expands related rows and cannot safely change the measure filter context.",
                422,
                "QUERY_EXPANDED_FILTER_CONTEXT",
            ));
        }
    }
    let reached = merge::reached(model, &base, false, false);
    for owner in refs.into_iter().chain(foreign.iter().cloned()) {
        let known = owners.contains(&owner);
        if known && reached.contains(&owner) {
            continue;
        }
        let repeated = foreign.contains(&owner);
        if known || related.contains(&owner) && !repeated || model.entity(&owner).is_none() {
            return Err(unsupported());
        }
        let grouped = aliases.iter().any(|((name, _), alias)| {
            *name == owner && q.group_by.iter().any(|key| key.fields().contains(alias))
        });
        if grouped && !repeated && q.measures().is_empty() {
            return Err(blend::refused(&format!(
                "Grouping by a field of '{owner}', which has no relationships, needs a measure."
            )));
        }
        detached.insert(owners.len());
        owners.push(owner);
        context = true;
    }
    if context && !blends.is_empty() {
        return Err(blend::refused(
            "Blended values cannot be combined with aggregate filters or changed filter contexts.",
        ));
    }
    let secondary = blends
        .iter()
        .map(|blend| blend.entity.clone())
        .collect::<BTreeSet<_>>();
    for owner in secondary {
        if owners.contains(&owner) || related.contains(&owner) && !model.rls_intents.is_empty() {
            return Err(blend::refused(
                "A blended source cannot also be related to the primary source of the visual.",
            ));
        }
        detached.insert(owners.len());
        owners.push(owner);
    }
    if owners.len() > 33 || q.select.is_empty() && owners.len() > 1 {
        return Err(unsupported());
    }
    for step in steps.iter().filter(|s| s.semi && !s.expands) {
        let owner = &owners[step.child];
        if q.select
            .iter()
            .map(|s| &s.expression)
            .chain(&q.group_by)
            .chain(having.iter().map(|p| &p.expression))
            .any(|e| {
                let fields = e.fields();
                aliases
                    .iter()
                    .any(|((o, _), alias)| o == owner && fields.contains(alias))
            })
        {
            return Err(unsupported());
        }
    }
    let standalone = |owner: &String| {
        owners
            .iter()
            .position(|name| name == owner)
            .is_some_and(|owner| standalone(&steps, owner))
    };
    let looked_up = merge::reached(model, &base, true, false);
    let mut bad = false;
    let mut apart = BTreeSet::new();
    let measured = q.select.iter().map(|item| &item.expression);
    for expression in measured.chain(having.iter().map(|p| &p.expression)) {
        expression.walk(&mut |e| {
            if e.kind != "agg" {
                return;
            }
            let Some(arg) = e.children.first() else {
                if e.entity != base && related.contains(&e.entity) && !standalone(&e.entity) {
                    apart.insert(e.entity.clone());
                }
                return;
            };
            let allowed = matches!(e.name.as_str(), "min" | "max") && q.group_by.contains(arg);
            let read = e.fields();
            let sources = aliases
                .iter()
                .filter(|(_, alias)| read.contains(*alias))
                .map(|((owner, _), _)| owner)
                .collect::<BTreeSet<_>>();
            if !allowed
                && sources
                    .iter()
                    .any(|owner| related.contains(owner) && *owner != &base)
            {
                match sources.first() {
                    Some(owner) if sources.len() == 1 && standalone(owner) => context = true,
                    Some(owner) if sources.len() == 1 => {
                        apart.insert((*owner).clone());
                    }
                    _ if sources.contains(&base)
                        && sources.iter().all(|owner| looked_up.contains(*owner)) =>
                    {
                        context = true;
                    }
                    _ => bad = true,
                }
            }
        });
    }
    if bad || (!apart.is_empty() && (!separable || apart.len() >= MAX_FACTS)) {
        return Err(unsupported());
    }
    if !apart.is_empty() {
        let facts = std::iter::once(base).chain(apart).collect();
        return merge::plan(model, QuerySpec { facts, ..given });
    }
    Ok(Plan {
        query: q,
        views: (0..owners.len()).collect(),
        parts: Vec::new(),
        counted: BTreeSet::new(),
        along: None,
        owners,
        steps,
        detached,
        having,
        context,
        aliases,
        blends,
    })
}

fn spread(steps: &mut [Step], mut shown: BTreeSet<usize>, mut limited: Option<BTreeSet<usize>>) {
    for step in steps.iter_mut().rev() {
        let limits = limited.as_mut().is_none_or(|owners| {
            owners.contains(&step.child) && {
                owners.insert(step.parent);
                true
            }
        });
        if shown.contains(&step.child) {
            step.expands |= step.semi;
            step.required &= limits || !(step.expands && step.child_unique);
            shown.insert(step.parent);
        }
    }
}

pub(crate) struct Source {
    pub ctes: Vec<String>,
    pub maps: Vec<crate::mapped::Map>,
    pub checks: Vec<(String, &'static str)>,
    pub fields: BTreeMap<String, PhysicalField>,
}
fn key_sql(
    [i, view]: [usize; 2],
    f: &PhysicalField,
    date: bool,
    unique: bool,
    as_text: bool,
    checks: &mut Vec<(String, &'static str)>,
) -> ServiceResult<String> {
    let col = ident(&f.name)?;
    let view = format!("snapshot_rows_{view}");
    if date {
        if !matches!(f.physical_type, T::String | T::Date | T::Timestamp) || f.timezone.is_some() {
            return Err(material(
                "Date-part relationship keys require naive date, timestamp or ISO text storage.",
            ));
        }
        if unique {
            checks.push((
                format!("SELECT 1 FROM {view} WHERE {col} IS NULL LIMIT 1"),
                "Date-part relationship one-side keys must not be blank.",
            ))
        }
        if f.physical_type == T::String {
            let pattern = r"[0-9]{4}-[0-9]{2}-[0-9]{2}(T([01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](\.[0-9]{1,9})?)?";
            checks.push((format!("SELECT 1 FROM {view} WHERE {col} IS NOT NULL AND (NOT regexp_full_match({col},'{pattern}') OR substr({col},1,4)='0000' OR TRY_CAST(substr({col},1,10) AS DATE) IS NULL) LIMIT 1"),"Date-part relationship key is not a naive date or timestamp."));
            return Ok(format!("CAST(substr(t{i}.{col},1,10) AS DATE)"));
        }
        return Ok(format!("CAST(t{i}.{col} AS DATE)"));
    }
    if as_text {
        return Ok(format!("CAST(t{i}.{col} AS VARCHAR)"));
    }
    Ok(format!("t{i}.{col}"))
}
fn whole_key(key: &str) -> String {
    format!("CASE WHEN {key}=floor({key}) THEN TRY_CAST({key} AS BIGINT) END")
}
fn duplicate([i, view]: [usize; 2], keys: &[String]) -> String {
    let present = keys
        .iter()
        .map(|k| format!("{k} IS NOT NULL"))
        .collect::<Vec<_>>()
        .join(" AND ");
    format!(
        "SELECT 1 FROM snapshot_rows_{view} t{i} WHERE {present} GROUP BY {} HAVING COUNT(*)>1 LIMIT 1",
        keys.join(",")
    )
}
pub(crate) fn source(
    plan: &mut Plan,
    model: &SemanticModel,
    manifests: &[DatasetManifest],
    access: &Access<'_>,
    b: &mut Bindings,
) -> ServiceResult<Source> {
    let mut fields = BTreeMap::new();
    let mut checks = Vec::new();
    let mut ctes = Vec::new();
    let mut projections = Vec::new();
    let mut conditions = vec![Vec::<String>::new(); manifests.len()];
    let mut dimensions = vec![Vec::<String>::new(); manifests.len()];
    let mut joins = Vec::new();
    let grouped: BTreeSet<String> = plan
        .query
        .group_by
        .iter()
        .flat_map(Expression::fields)
        .collect();
    let mut matches = vec![String::new(); manifests.len()];
    let mut derived = vec![BTreeMap::<String, PhysicalField>::new(); manifests.len()];
    let mut added = vec![String::new(); manifests.len()];
    for (i, m) in manifests.iter().enumerate() {
        let mut names = BTreeSet::new();
        for f in &m.schema {
            let n = f.name.to_lowercase();
            if matches!(n.as_str(), "file_row_number" | "__snapshot_row")
                || n.starts_with("__snapshot_derived_")
                || !names.insert(n)
            {
                return Err(unsupported());
            }
        }
        conditions[i].push(rls::compile(model, &m.datasource, &m.schema, access, b)?);
        if i == 0 && plan.query.select.is_empty() {
            for f in &m.schema {
                let n = plan.aliases.len();
                let binding = plan
                    .aliases
                    .entry((m.datasource.clone(), f.name.clone()))
                    .or_insert_with(|| format!("__lookup_{n}"));
                plan.query.select.push(SelectItem {
                    expression: Expression::field(binding),
                    alias: f.name.clone(),
                });
            }
        }
        for ((owner, name), alias) in &plan.aliases {
            if owner != &m.datasource {
                continue;
            }
            let f = match m.schema.iter().find(|f| &f.name == name) {
                Some(f) => f.clone(),
                None if derived[i].contains_key(name) => derived[i][name].clone(),
                None => {
                    let expression = model
                        .derived
                        .get(&(owner.clone(), name.clone()))
                        .ok_or_else(|| {
                            material("Relationship physical source_column is missing.")
                        })?;
                    let local = m
                        .schema
                        .iter()
                        .map(|f| (f.name.clone(), f.clone()))
                        .collect();
                    let mut sql = Sql {
                        fields: &local,
                        params: b,
                        query: &plan.query,
                    };
                    let field = PhysicalField {
                        name: name.clone(),
                        nullable: true,
                        physical_type: sql.kind(expression).ok_or_else(unsupported)?,
                        precision: None,
                        scale: None,
                        time_unit: None,
                        timezone: None,
                    };
                    added[i] += &format!(",{} AS {}", sql.expr(expression)?, ident(name)?);
                    derived[i].insert(name.clone(), field.clone());
                    field
                }
            };
            fields.insert(alias.clone(), f);
            let col = format!("t{i}.{} AS {}", ident(name)?, ident(alias)?);
            dimensions[i].push(col.clone());
            let semi = plan.steps.iter().find(|s| s.child == i && s.semi);
            if !plan.detached.contains(&i)
                && semi.is_none_or(|s| s.expands && grouped.contains(alias))
            {
                projections.push(col)
            }
        }
    }
    let mut links = Vec::new();
    for step in &plan.steps {
        let (p, c) = (step.parent, step.child);
        let mut left = Vec::new();
        let mut right = Vec::new();
        let mut listed = BTreeSet::new();
        for (l, r) in step.parent_keys.iter().zip(&step.child_keys) {
            let field = |i: usize, k: &str| {
                model
                    .field(&plan.owners[i], k)
                    .filter(|f| f.expression.is_none())
                    .ok_or_else(unsupported)
            };
            let lf = field(p, l)?;
            let rf = field(c, r)?;
            let a = manifests[p]
                .schema
                .iter()
                .find(|x| x.name == lf.physical())
                .ok_or_else(invalid)?;
            let z = manifests[c]
                .schema
                .iter()
                .find(|x| x.name == rf.physical())
                .ok_or_else(invalid)?;
            let integer = step
                .integer_owner(&lf.data_type, &rf.data_type)
                .filter(|owner| {
                    let (number, text) = if *owner == p { (a, z) } else { (z, a) };
                    number.physical_type == T::Int64 && text.physical_type == T::String
                });
            let whole = [(a, z), (z, a)].map(|(f, other)| {
                !step.date_part
                    && matches!(f.physical_type, T::Float64 | T::Decimal)
                    && other.physical_type == T::Int64
            });
            if integer.is_none()
                && whole == [false, false]
                && !step.date_part
                && (a.physical_type, a.time_unit, &a.timezone)
                    != (z.physical_type, z.time_unit, &z.timezone)
            {
                return Err(material(
                    "Relationship keys require identical physical types.",
                ));
            }
            let from = key_sql(
                [p, plan.views[p]],
                a,
                step.date_part,
                step.parent_unique,
                integer == Some(p),
                &mut checks,
            )?;
            let to = key_sql(
                [c, plan.views[c]],
                z,
                step.date_part,
                step.child_unique,
                integer == Some(c),
                &mut checks,
            )?;
            listed.insert(ident(&z.name)?);
            left.push(if whole[0] { whole_key(&from) } else { from });
            right.push(if whole[1] { whole_key(&to) } else { to });
        }
        if step.child_unique {
            checks.push((
                duplicate([c, plan.views[c]], &right),
                "Duplicate lookup key would cause aggregate fanout.",
            ))
        }
        if step.parent_unique {
            checks.push((
                duplicate([p, plan.views[p]], &left),
                if step.child_unique {
                    "Duplicate fact key violates one-to-one relationship."
                } else {
                    "Duplicate key violates one-side relationship uniqueness."
                },
            ))
        }
        let on = left
            .iter()
            .zip(&right)
            .map(|(a, b)| format!("{a}={b}"))
            .collect::<Vec<_>>()
            .join(" AND ");
        if !step.semi {
            joins.push(format!("LEFT JOIN secured_{c} t{c} ON {on}"))
        }
        if step.expands {
            for ((owner, name), alias) in &plan.aliases {
                if *owner == plan.owners[c] && grouped.contains(alias) {
                    listed.insert(ident(name)?);
                }
            }
            for next in plan.steps.iter().filter(|s| s.expands && s.parent == c) {
                for key in &next.parent_keys {
                    let field = model.field(&plan.owners[c], key);
                    listed.insert(ident(field.ok_or_else(unsupported)?.physical())?);
                }
            }
            let listed = listed.into_iter().collect::<Vec<_>>().join(",");
            let join = if step.child_unique {
                "LEFT JOIN"
            } else {
                "JOIN"
            };
            joins.push(format!(
                "{join} (SELECT DISTINCT {listed} FROM secured_{c}) t{c} ON {on}"
            ));
        }
        if step.expands && step.parent_unique && p != 0 {
            if plan.steps.iter().any(|s| s.child == p && s.parent != 0) {
                return Err(unsupported());
            }
            let unmatched = |table: usize, on: &str| {
                format!(
                    "EXISTS (SELECT 1 FROM snapshot_rows_{} t{table} WHERE NOT EXISTS (SELECT 1 FROM snapshot_rows_{} t{p} WHERE {on}))",
                    plan.views[table], plan.views[p]
                )
            };
            checks.push((
                format!(
                    "SELECT 1 WHERE {} AND {}",
                    unmatched(0, &matches[p]),
                    unmatched(c, &on)
                ),
                "Rows without a key in the shared table cannot be grouped exactly.",
            ));
        }
        matches[c].clone_from(&on);
        if step.required {
            links.push((
                p,
                format!("EXISTS (SELECT 1 FROM secured_{c} t{c} WHERE {on})"),
            ))
        }
        if step.semi {
            for mut filter in std::mem::take(&mut plan.query.filters) {
                let refs = filter.expression.fields();
                if !refs.iter().any(|a| plan.owner(a) == Some(c)) {
                    plan.query.filters.push(filter);
                    continue;
                }
                if filter.expression.kind != "field_ref" {
                    return Err(unsupported());
                }
                let f = fields
                    .get(&filter.expression.name)
                    .ok_or_else(unsupported)?;
                filter.expression.name = f.name.clone();
                let local = BTreeMap::from([(f.name.clone(), f.clone())]);
                let mut sql = Sql {
                    fields: &local,
                    params: b,
                    query: &plan.query,
                };
                conditions[c].push(sql.filter(&filter)?);
            }
        }
    }
    for (p, test) in links {
        conditions[p].push(test)
    }
    for i in (0..manifests.len()).rev() {
        ctes.push(format!(
            "secured_{i} AS (SELECT *{} FROM snapshot_rows_{} t{i} WHERE {})",
            added[i],
            plan.views[i],
            conditions[i].join(" AND ")
        ));
        if plan.context && !dimensions[i].is_empty() {
            ctes.push(format!(
                "dimension_{i} AS (SELECT {} FROM secured_{i} t{i})",
                dimensions[i].join(",")
            ))
        }
    }
    projections.push("t0.__snapshot_row AS __snapshot_row".into());
    let rows = if plan.blends.is_empty() {
        "__secured"
    } else {
        "__primary"
    };
    let chained = plan.steps.iter().any(|step| {
        step.expands
            && plan
                .steps
                .iter()
                .any(|s| s.expands && s.child == step.parent)
    });
    ctes.push(format!(
        "{rows} AS (SELECT {}{} FROM secured_0 t0 {})",
        if chained { "DISTINCT " } else { "" },
        projections.join(","),
        joins.join(" ")
    ));
    if !plan.blends.is_empty() {
        ctes.extend(blend::compile(
            &plan.blends,
            &plan.owners,
            &dimensions,
            &mut fields,
            &plan.query,
            b,
        )?);
    }
    Ok(Source {
        ctes,
        checks,
        fields,
        maps: Vec::new(),
    })
}
