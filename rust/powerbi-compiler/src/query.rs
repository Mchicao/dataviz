use crate::compile::SortKey;
use crate::py::{Res, Tables, Work, reject, value_error};
use crate::request::Model;
use dataviz_render_plan::RankedValue;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

pub struct Cond {
    pub filter_id: String,
    pub name: String,
    pub target_field: String,
    pub operator: String,
    pub values: Vec<Value>,
    pub scope: &'static str,
    pub target_visual_ids: Vec<String>,
    pub interactive: bool,
    pub inert: bool,
}

pub struct Binding {
    pub field_name: String,
    pub role: &'static str,
    pub sort: Option<&'static str>,
    pub aggregation: Option<&'static str>,
    pub hidden_sort: Option<String>,
}

pub struct VisualView<'a> {
    pub properties: &'a Value,
    pub visual_id: &'a str,
    pub unavailable: bool,
    pub native_type: &'a str,
    pub bindings: &'a [Binding],
    pub reduction: Option<&'a Value>,
    pub limit: Value,
    pub keeps_blank_rows: bool,
    pub ranked: &'a [RankedValue<'a>],
}

pub struct Interaction<'a> {
    pub global_filters: &'a [Cond],
    pub pages: &'a [(String, Vec<Cond>)],
}

#[derive(Clone, PartialEq)]
pub enum Resolved {
    Measure(String),
    Param(String),
    Field { entity: String, name: String },
    Aggregate(&'static str, Box<Resolved>),
    Ranked(Value),
}

impl Resolved {
    fn to_json(&self) -> Value {
        let (kind, name, entity) = match self {
            Resolved::Measure(name) => ("measure_ref", name.as_str(), ""),
            Resolved::Param(name) => ("parameter_ref", name.as_str(), ""),
            Resolved::Field { entity, name } => ("field_ref", name.as_str(), entity.as_str()),
            Resolved::Aggregate(op, field) => {
                return json!({"kind":"agg","value":null,"data_type":"unknown","name":op,
                    "entity":"","op":"","distinct":false,"children":[field.to_json()]});
            }
            Resolved::Ranked(expression) => return expression.clone(),
        };
        json!({"kind":kind,"value":null,"data_type":"unknown","name":name,"entity":entity,"op":"","distinct":false,"children":[]})
    }
}

#[derive(Clone, PartialEq)]
enum Identity {
    Measure(String),
    Field(String, String),
    Text(String),
}

struct Seen {
    identity: Identity,
    parent: Option<Rc<Seen>>,
}

fn seen_contains(mut seen: &Option<Rc<Seen>>, identity: &Identity) -> bool {
    while let Some(link) = seen {
        if link.identity == *identity {
            return true;
        }
        seen = &link.parent;
    }
    false
}

#[derive(Clone)]
enum Item {
    Arena(usize),
    Measure(String),
    Field { entity: String, name: String },
}

pub struct Lookup<'a> {
    model: &'a Model,
    tables: &'a Tables,
    metrics: HashMap<&'a str, usize>,
    parameters: HashSet<&'a str>,
    by_name: HashMap<String, Vec<(usize, usize)>>,
    calculated: HashMap<(&'a str, &'a str), usize>,
}

impl<'a> Lookup<'a> {
    pub fn new(model: &'a Model, tables: &'a Tables) -> Self {
        let mut lookup = Self {
            model,
            tables,
            metrics: HashMap::new(),
            parameters: model.parameters.iter().map(String::as_str).collect(),
            by_name: HashMap::new(),
            calculated: HashMap::new(),
        };
        for (index, metric) in model.metrics.iter().enumerate() {
            lookup.metrics.insert(metric.name.as_str(), index);
        }
        for (entity_index, entity) in model.entities.iter().enumerate() {
            for (field_index, field) in entity.fields.iter().enumerate() {
                let pair = (entity_index, field_index);
                lookup
                    .by_name
                    .entry(field.name.clone())
                    .or_default()
                    .push(pair);
                lookup
                    .by_name
                    .entry(format!("{}.{}", entity.name, field.name))
                    .or_default()
                    .push(pair);
                if let Some(expr) = field.expr {
                    lookup
                        .calculated
                        .insert((entity.name.as_str(), field.name.as_str()), expr);
                }
            }
        }
        lookup
    }

    fn entity_field(&self, name: &str) -> Res<(String, String)> {
        match self.by_name.get(name).map(Vec::as_slice) {
            Some([(entity, field)]) => {
                let entity = &self.model.entities[*entity];
                Ok((entity.name.clone(), entity.fields[*field].name.clone()))
            }
            _ => Err(value_error(format!(
                "field {} is missing or ambiguous",
                self.tables.repr(name)
            ))),
        }
    }

    fn describe(&self, item: &Item) -> (String, String, String) {
        match item {
            Item::Arena(index) => {
                let node = &self.model.arena[*index];
                (node.kind.clone(), node.name.clone(), node.entity.clone())
            }
            Item::Measure(name) => ("measure_ref".to_owned(), name.clone(), String::new()),
            Item::Field { entity, name } => ("field_ref".to_owned(), name.clone(), entity.clone()),
        }
    }

    fn children(&self, item: &Item) -> &[usize] {
        match item {
            Item::Arena(index) => &self.model.arena[*index].kids,
            _ => &[],
        }
    }

    fn dependencies(&self, root: Item, sources: &mut BTreeSet<String>, work: &mut Work) -> Res<()> {
        let mut stack: Vec<(Item, Option<Rc<Seen>>, String)> = vec![(root, None, String::new())];
        while let Some((item, seen, context)) = stack.pop() {
            work.tick()?;
            let (kind, name, entity) = self.describe(&item);
            if kind == "modify" && name == "selected_value" {
                continue;
            }
            if kind == "agg" && !entity.is_empty() {
                sources.insert(entity.clone());
            }
            for child in self.children(&item).iter().rev() {
                stack.push((Item::Arena(*child), seen.clone(), context.clone()));
            }
            match kind.as_str() {
                "opaque" => return Err(value_error("opaque expression cannot be executed")),
                "measure_ref" => {
                    let Some(index) = self.metrics.get(name.as_str()) else {
                        return Err(value_error(format!(
                            "metric {} is missing",
                            self.tables.repr(&name)
                        )));
                    };
                    let metric = &self.model.metrics[*index];
                    let identity = Identity::Measure(metric.name.clone());
                    if seen_contains(&seen, &identity) {
                        return Err(value_error("cyclic metric dependency"));
                    }
                    let nested = Some(Rc::new(Seen {
                        identity,
                        parent: seen.clone(),
                    }));
                    stack.push((Item::Arena(metric.expr), nested, metric.entity.clone()));
                }
                "field_ref" => {
                    let owner = if entity.is_empty() {
                        context.clone()
                    } else {
                        entity
                    };
                    let lookup = if owner.is_empty() {
                        name.clone()
                    } else {
                        format!("{owner}.{name}")
                    };
                    let (entity, field) = self.entity_field(&lookup)?;
                    sources.insert(entity.clone());
                    let identity = Identity::Field(entity.clone(), field.clone());
                    if seen_contains(&seen, &identity) {
                        return Err(value_error("cyclic calculated field dependency"));
                    }
                    if let Some(expr) = self.calculated.get(&(entity.as_str(), field.as_str())) {
                        let nested = Some(Rc::new(Seen {
                            identity,
                            parent: seen.clone(),
                        }));
                        stack.push((Item::Arena(*expr), nested, entity));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn aggregated(&self, root: Item, work: &mut Work) -> Res<bool> {
        let mut stack: Vec<(Item, Option<Rc<Seen>>)> = vec![(root, None)];
        while let Some((item, seen)) = stack.pop() {
            work.tick()?;
            let (kind, name, entity) = self.describe(&item);
            if kind == "agg"
                || (kind == "modify" && matches!(name.as_str(), "in_scope" | "selected_value"))
            {
                return Ok(true);
            }
            for child in self.children(&item).iter().rev() {
                stack.push((Item::Arena(*child), seen.clone()));
            }
            let (identity, nested) = match kind.as_str() {
                "measure_ref" => {
                    let Some(index) = self.metrics.get(name.as_str()) else {
                        return reject("missing_metric_during_aggregate_scan");
                    };
                    (
                        Identity::Text(format!("measure:{name}")),
                        Some(self.model.metrics[*index].expr),
                    )
                }
                "field_ref" => {
                    let lookup = if entity.is_empty() {
                        name.clone()
                    } else {
                        format!("{entity}.{name}")
                    };
                    let (entity, field) = self.entity_field(&lookup)?;
                    let nested = self
                        .calculated
                        .get(&(entity.as_str(), field.as_str()))
                        .copied();
                    (Identity::Text(format!("field:{entity}.{field}")), nested)
                }
                _ => continue,
            };
            if let Some(expr) = nested
                && !seen_contains(&seen, &identity)
            {
                let link = Some(Rc::new(Seen {
                    identity,
                    parent: seen.clone(),
                }));
                stack.push((Item::Arena(expr), link));
            }
        }
        Ok(false)
    }

    pub fn resolve(
        &self,
        name: &str,
        sources: &mut BTreeSet<String>,
        work: &mut Work,
    ) -> Res<Resolved> {
        if self.metrics.contains_key(name) {
            self.dependencies(Item::Measure(name.to_owned()), sources, work)?;
            return Ok(Resolved::Measure(name.to_owned()));
        }
        if self.parameters.contains(name) {
            return Ok(Resolved::Param(name.to_owned()));
        }
        self.resolve_field(name, sources, work)
    }

    fn resolve_field(
        &self,
        name: &str,
        sources: &mut BTreeSet<String>,
        work: &mut Work,
    ) -> Res<Resolved> {
        let (entity, field) = self.entity_field(name)?;
        self.dependencies(
            Item::Field {
                entity: entity.clone(),
                name: field.clone(),
            },
            sources,
            work,
        )?;
        Ok(Resolved::Field {
            entity,
            name: field,
        })
    }

    fn ranked(
        &self,
        value: &RankedValue<'_>,
        sources: &mut BTreeSet<String>,
        work: &mut Work,
    ) -> Res<Resolved> {
        self.dependencies(Item::Measure(value.measure.to_owned()), sources, work)?;
        for name in [Some(value.key), value.column].into_iter().flatten() {
            let item = Item::Field {
                entity: value.entity.to_owned(),
                name: name.to_owned(),
            };
            self.dependencies(item, sources, work)?;
        }
        Ok(Resolved::Ranked(value.expression()))
    }

    fn is_aggregated(&self, resolved: &Resolved, work: &mut Work) -> Res<bool> {
        match resolved {
            Resolved::Aggregate(..) | Resolved::Ranked(_) => Ok(true),
            Resolved::Measure(name) => self.aggregated(Item::Measure(name.clone()), work),
            Resolved::Param(_) => Ok(false),
            Resolved::Field { entity, name } => self.aggregated(
                Item::Field {
                    entity: entity.clone(),
                    name: name.clone(),
                },
                work,
            ),
        }
    }

    fn reference(&self, name: &str) -> String {
        let kind = if self.metrics.contains_key(name) {
            "measure"
        } else if self.parameters.contains(name) {
            "parameter"
        } else {
            "field"
        };
        format!("{kind}:{name}")
    }
}

pub fn sort_by_json(
    lookup: &Lookup<'_>,
    keys: &[(SortKey, Option<&'static str>)],
    work: &mut Work,
) -> Res<Vec<Value>> {
    let mut read = BTreeSet::new();
    let mut sorts = Vec::with_capacity(keys.len());
    for (key, aggregate) in keys {
        let name = key
            .reference
            .split_once(':')
            .map_or(key.reference.as_str(), |(_, tail)| tail);
        let mut expression = lookup.resolve(name, &mut read, work)?;
        if let Some(op) = aggregate {
            if !matches!(expression, Resolved::Field { .. }) {
                return Err(value_error(
                    "binding aggregation requires an allowed aggregate over a field",
                ));
            }
            expression = Resolved::Aggregate(op, Box::new(expression));
        }
        if matches!(expression, Resolved::Param(_) | Resolved::Ranked(_)) {
            return Err(value_error("a saved sort requires a field or a measure"));
        }
        sorts.push(json!({"expression": expression.to_json(), "direction": key.direction}));
    }
    Ok(sorts)
}

fn predicate(op: &str, expression: &Resolved, values: &[Value]) -> Res<Value> {
    let reason = match op {
        "is_null" | "is_not_null" if !values.is_empty() => Some(format!("{op} no admite valores")),
        "in" | "not_in" if values.is_empty() => Some(format!("{op} requiere al menos un valor")),
        "between" if values.len() != 2 => {
            Some("between requiere exactamente dos valores".to_owned())
        }
        "relative_date" if values.len() != 4 => {
            Some("relative_date requiere cuatro valores".into())
        }
        "is_null" | "is_not_null" | "in" | "not_in" | "between" | "relative_date" => None,
        _ if values.len() != 1 => Some(format!("{op} requiere exactamente un valor")),
        _ => None,
    };
    match reason {
        Some(message) => Err(value_error(message)),
        None => Ok(json!({"op":op,"expression":expression.to_json(),"values":values})),
    }
}

fn query_operator(operator: &str) -> Res<&'static str> {
    Ok(match operator {
        "equals" => "eq",
        "not_equals" => "ne",
        "greater_than" => "gt",
        "less_than" => "lt",
        "greater_than_or_equals" => "gte",
        "less_than_or_equals" => "lte",
        "in" => "in",
        "not_in" => "not_in",
        "between" => "between",
        "relative_date" => "relative_date",
        "is_not_null" => "is_not_null",
        "contains" => "contains",
        "not_contains" => "not_contains",
        "starts_with" => "starts_with",
        "not_starts_with" => "not_starts_with",
        _ => return reject("unknown_filter_operator"),
    })
}

#[test]
fn imported_date_predicates_keep_qualified_fields_and_exact_arity() {
    let field = Resolved::Field {
        entity: "Calendar".into(),
        name: "Day".into(),
    };
    for (operator, values) in [
        (
            "relative_date",
            vec![json!("last"), json!(2), json!("day"), json!(true)],
        ),
        ("is_not_null", vec![]),
    ] {
        let op = query_operator(operator).unwrap();
        let filter = predicate(op, &field, &values).unwrap();
        assert_eq!(filter["op"], operator);
        assert_eq!(filter["expression"]["entity"], "Calendar");
        assert_eq!(filter["expression"]["name"], "Day");
        assert_eq!(filter["values"], json!(values));
        assert!(predicate(op, &field, &[Value::Null]).is_err());
    }
}

pub fn snapshot(
    lookup: &Lookup<'_>,
    visual: &VisualView<'_>,
    page_id: &str,
    interaction: &Interaction<'_>,
    work: &mut Work,
) -> Res<Value> {
    if visual.unavailable {
        return Err(value_error("source query has no exact translation"));
    }
    let mut read: BTreeSet<String> = BTreeSet::new();
    let mut projections: Vec<(String, Resolved)> = Vec::new();
    let mut sort_by: Vec<(Result<Resolved, &str>, &'static str)> = Vec::new();
    let mut combo = dataviz_render_plan::ComboRoles::default();
    for binding in visual.bindings {
        let mut expression = lookup.resolve(&binding.field_name, &mut read, work)?;
        if let Some(op) = binding.aggregation {
            if !matches!(expression, Resolved::Field { .. }) {
                return Err(value_error(
                    "binding aggregation requires an allowed aggregate over a field",
                ));
            }
            expression = Resolved::Aggregate(op, Box::new(expression));
        }
        let reference = lookup.reference(&binding.field_name);
        if matches!(expression, Resolved::Param(_)) {
            continue;
        }
        let mut alias = reference
            .split_once(':')
            .map_or(String::new(), |(_, tail)| tail.to_owned());
        let existing = projections.iter().position(|(key, _)| *key == alias);
        if existing.is_some_and(|at| projections[at].1 != expression) {
            alias = format!("{alias}__{}", binding.aggregation.unwrap_or("value"));
            let clash = projections.iter().position(|(key, _)| *key == alias);
            if clash.is_some_and(|at| projections[at].1 != expression) {
                return Err(value_error("binding aliases collide"));
            }
        }
        let hidden_sort = binding.sort.and(binding.hidden_sort.as_ref());
        combo.add(binding.role, &alias, hidden_sort.map(|_| sort_by.len()));
        if let Some(direction) = binding.sort {
            let target = binding
                .hidden_sort
                .as_deref()
                .map_or_else(|| Ok(expression.clone()), Err);
            sort_by.push((target, direction));
        }
        match projections.iter().position(|(key, _)| *key == alias) {
            Some(at) => projections[at].1 = expression,
            None => projections.push((alias, expression)),
        }
    }
    for value in visual.ranked {
        if projections.iter().any(|(alias, _)| *alias == value.alias()) {
            return Err(value_error("binding aliases collide"));
        }
        let expression = lookup.ranked(value, &mut read, work)?;
        projections.push((value.alias(), expression));
    }
    if projections.is_empty() {
        return Ok(Value::Null);
    }
    if read.is_empty()
        && let [(_, Resolved::Measure(name))] = projections.as_slice()
        && let Some(index) = lookup.metrics.get(name.as_str())
    {
        let expression = &lookup.model.arena[lookup.model.metrics[*index].expr];
        if expression.kind == "modify"
            && expression.name == "selected_value"
            && let [key, _] = expression.kids.as_slice()
            && lookup.model.arena[*key].kind == "field_ref"
            && !lookup.model.arena[*key].entity.is_empty()
        {
            lookup.dependencies(Item::Arena(*key), &mut read, work)?;
        }
    }
    let mut sources = read.clone();
    let filter_scope =
        dataviz_render_plan::FilterScope::for_visual(&sources, &lookup.model.filter_reach);
    let mut filters: Vec<Value> = Vec::new();
    let page_conditions = interaction.pages.iter().flat_map(|(id, conditions)| {
        conditions
            .iter()
            .filter(move |condition| id == page_id || condition.scope == "workbook")
    });
    for condition in interaction.global_filters.iter().chain(page_conditions) {
        work.tick()?;
        if condition.inert {
            continue;
        }
        if condition.scope == "visual" && condition.target_visual_ids.is_empty() {
            return Err(value_error(
                "visual filter requires explicit target visual ids",
            ));
        }
        if !condition.target_visual_ids.is_empty()
            && !condition
                .target_visual_ids
                .iter()
                .any(|id| id == visual.visual_id)
        {
            continue;
        }
        if condition.operator == "top_n" {
            let (count, ranked) =
                dataviz_render_plan::ranking_args(condition.scope, &condition.values)
                    .ok_or_else(|| value_error("unsupported visual ranking filter"))?;
            let column = lookup.resolve_field(&condition.target_field, &mut read, work)?;
            let is_shown = projections.iter().any(|(_, field)| field == &column);
            let metric = match ranked {
                dataviz_render_plan::RankedBy::Measure(owner, name)
                    if is_shown
                        && lookup
                            .metrics
                            .get(name)
                            .is_some_and(|i| lookup.model.metrics[*i].entity == owner) =>
                {
                    lookup.resolve(name, &mut read, work)?
                }
                dataviz_render_plan::RankedBy::Measure(..) => {
                    return Err(value_error("unresolved visual ranking target"));
                }
                dataviz_render_plan::RankedBy::Aggregate(function, field) => {
                    let field = lookup.resolve_field(field, &mut read, work)?;
                    let is_ranked = is_shown
                        || matches!(&field, Resolved::Field { entity, .. } if filter_scope.ranks_hidden(function, entity));
                    if !is_ranked {
                        return Err(value_error("unresolved visual ranking target"));
                    }
                    Resolved::Aggregate(function, Box::new(field))
                }
            };
            filters.push(dataviz_render_plan::ranking_predicate(
                count,
                column.to_json(),
                metric.to_json(),
            ));
            continue;
        }
        let operator = query_operator(&condition.operator)?;
        let expression = if let Some((function, field)) =
            dataviz_render_plan::aggregate_filter(&condition.target_field)
        {
            if condition.scope != "visual"
                || !dataviz_render_plan::compares_measures(operator, &condition.values)
            {
                return Err(value_error("unsupported visual aggregate filter"));
            }
            let field = lookup.resolve_field(field, &mut read, work)?;
            Resolved::Aggregate(function, Box::new(field))
        } else if let Some(qualified) = condition.target_field.strip_prefix("measure:") {
            let (owner, name) = qualified.split_once('.').unwrap_or_default();
            if condition.scope != "visual"
                || !dataviz_render_plan::compares_measures(operator, &condition.values)
                || !lookup
                    .metrics
                    .get(name)
                    .is_some_and(|i| lookup.model.metrics[*i].entity == owner)
            {
                return Err(value_error(
                    "unsupported or unresolved visual measure filter",
                ));
            }
            lookup.resolve(name, &mut read, work)?
        } else if matches!(operator, "relative_date" | "is_not_null")
            || condition.target_field.contains('.')
        {
            let mut dependencies = BTreeSet::new();
            let field = lookup.resolve_field(&condition.target_field, &mut dependencies, work)?;
            if let Resolved::Field { entity, .. } = &field
                && filter_scope.excludes_field(entity)
            {
                continue;
            }
            sources.extend(dependencies);
            field
        } else {
            lookup.resolve(&condition.target_field, &mut sources, work)?
        };
        filters.push(predicate(operator, &expression, &condition.values)?);
    }
    let mut flags = Vec::with_capacity(projections.len());
    for (_, expression) in &projections {
        let flag = lookup.is_aggregated(expression, work)?;
        flags.push(flag);
    }
    let mut sorts: Vec<Value> = Vec::with_capacity(sort_by.len());
    for (target, direction) in sort_by {
        let expression = match target {
            Ok(expression) => expression,
            Err(name) if name.starts_with("measure:") => {
                let expression = lookup.resolve(&name["measure:".len()..], &mut read, work)?;
                if !matches!(expression, Resolved::Measure(_)) {
                    return Err(value_error("sort_by_columns target must be a field"));
                }
                expression
            }
            Err(name) => {
                let expression = lookup.resolve(name, &mut read, work)?;
                if !matches!(expression, Resolved::Field { .. }) {
                    return Err(value_error("sort_by_columns target must be a field"));
                }
                let alias = format!("__sort_{}", sorts.len());
                if projections.iter().any(|(key, _)| *key == alias) {
                    return Err(value_error("binding aliases collide"));
                }
                projections.push((alias, expression.clone()));
                flags.push(false);
                expression
            }
        };
        sorts.push(json!({"expression":expression.to_json(),"direction":direction}));
    }
    sources.extend(read.iter().cloned());
    if sources.is_empty() && lookup.model.entities.len() == 1 {
        sources.insert(lookup.model.entities[0].name.clone());
    }
    let mut facts = Vec::new();
    let mut constant = false;
    let from = match dataviz_render_plan::visual_source(
        &sources,
        flags.iter().all(|v| *v),
        visual.native_type,
        &lookup.model.lookups,
    ) {
        Some(from) => from,
        None => {
            let mut groups = BTreeSet::new();
            for ((_, expression), _) in projections.iter().zip(&flags).filter(|(_, flag)| !**flag) {
                if let Resolved::Field { entity, name } = expression {
                    let item = Item::Field {
                        entity: entity.clone(),
                        name: name.clone(),
                    };
                    lookup.dependencies(item, &mut groups, work)?;
                }
            }
            let mut used = BTreeSet::new();
            for (_, expression) in &projections {
                if let Resolved::Measure(name) = expression {
                    lookup.dependencies(Item::Measure(name.clone()), &mut used, work)?;
                }
            }
            for value in visual.ranked {
                lookup.ranked(value, &mut used, work)?;
            }
            let measured = flags.contains(&true);
            let axes = if measured { &groups } else { &used };
            let apart =
                dataviz_render_plan::disconnected(&groups, axes, &lookup.model.filter_reach);
            let reason = if measured {
                match dataviz_render_plan::query_facts(
                    &read,
                    &groups,
                    &apart,
                    &lookup.model.lookups,
                    &lookup.model.bridged_lookups,
                    dataviz_render_plan::needs_a_measure(&filters)
                        .then_some(&lookup.model.related_lookups),
                ) {
                    Ok(found) => {
                        facts = found;
                        None
                    }
                    Err(reason) => Some(reason),
                }
            } else {
                Some("visual query requires exactly one unambiguous entity; cross-source joins are not inferred".to_owned())
            };
            match reason {
                None => facts[0].as_str(),
                Some(reason) => match dataviz_render_plan::related_source(
                    &sources,
                    &read,
                    &groups,
                    &apart,
                    &lookup.model.lookups,
                    &lookup.model.related_lookups,
                    &lookup.model.spread_lookups,
                )
                .or_else(|| {
                    if measured {
                        dataviz_render_plan::independent_axes(&sources, &groups, &apart, &used)
                    } else {
                        None
                    }
                }) {
                    Some(from) => from,
                    None => {
                        constant = read.is_empty()
                            && !flags.contains(&true)
                            && dataviz_render_plan::reads_rows_only(&filters);
                        let owner = projections
                            .iter()
                            .find_map(|(_, value)| match value {
                                Resolved::Measure(name) => lookup.metrics.get(name.as_str()),
                                _ => None,
                            })
                            .map_or("", |index| lookup.model.metrics[*index].entity.as_str());
                        constant
                            .then(|| {
                                dataviz_render_plan::constant_source(
                                    owner,
                                    lookup
                                        .model
                                        .entities
                                        .iter()
                                        .filter(|entity| !entity.fields.is_empty())
                                        .map(|entity| entity.name.as_str()),
                                    &lookup.model.filter_reach,
                                )
                            })
                            .flatten()
                            .ok_or_else(|| value_error(reason))?
                    }
                },
            }
        }
    };
    let shown = |expression: &Resolved| {
        let value = expression.to_json();
        if constant {
            dataviz_render_plan::constant_value(&value)
        } else {
            value
        }
    };
    if constant {
        filters.clear();
        sorts.clear();
    }
    if from.is_empty() {
        return Err(value_error("from_datasource es obligatorio"));
    }
    let select: Vec<Value> = projections
        .iter()
        .map(|(alias, expression)| json!({"expression":shown(expression),"alias":alias}))
        .collect();
    let group_by: Vec<Value> = projections
        .iter()
        .zip(&flags)
        .filter(|(_, flag)| !**flag && !constant)
        .map(|((_, expression), _)| expression.to_json())
        .collect();
    let mut query = json!({
        "from_datasource": from,
        "select": select,
        "filters": filters,
        "group_by": group_by,
        "sort_by": sorts,
        "limit": visual.limit,
        "parameters": {},
        "selections": []
    });
    if !facts.is_empty() {
        if !visual.ranked.is_empty() {
            return Err(value_error(dataviz_render_plan::RANKED_FACTS));
        }
        query["facts"] = json!(facts);
    }
    if !dataviz_render_plan::is_hidden_ranking_exact(&query) {
        return Err(value_error(dataviz_render_plan::HIDDEN_RANKING));
    }
    let mut query = dataviz_render_plan::blank_rules(
        combo.restore_lines(query, visual.native_type),
        visual.native_type,
        visual.keeps_blank_rows,
    );
    if let Some(name) = dataviz_render_plan::supplemental_measure(visual.properties, &query) {
        let mut inputs = BTreeSet::new();
        let expression = lookup.resolve(name, &mut inputs, work)?;
        if matches!(expression, Resolved::Measure(_))
            && inputs.is_subset(&read)
            && lookup.is_aggregated(&expression, work)?
            && let Some(select) = query["select"].as_array_mut()
        {
            select.push(json!({"alias":"__format_color","expression":expression.to_json()}));
        }
    }
    Ok(dataviz_render_plan::initial_window(query, visual.reduction))
}
