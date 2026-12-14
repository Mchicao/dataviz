use crate::py::{Res, Tables, Work, reject, value_error};
use crate::request::Model;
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
}

pub struct Binding {
    pub field_name: String,
    pub sort: Option<&'static str>,
    pub aggregation: Option<&'static str>,
    pub hidden_sort: Option<String>,
}

pub struct VisualView<'a> {
    pub visual_id: &'a str,
    pub unavailable: bool,
    pub bindings: &'a [Binding],
    pub reduction: Option<&'a Value>,
    pub limit: Value,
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
            if kind == "agg" {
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

    fn is_aggregated(&self, resolved: &Resolved, work: &mut Work) -> Res<bool> {
        match resolved {
            Resolved::Aggregate(..) => Ok(true),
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
        "in" => "in",
        "not_in" => "not_in",
        "between" => "between",
        "relative_date" => "relative_date",
        "is_not_null" => "is_not_null",
        "contains" => "contains",
        "not_contains" => "not_contains",
        "starts_with" => "starts_with",
        "not_starts_with" => "not_starts_with",
        "ends_with" => "ends_with",
        "not_ends_with" => "not_ends_with",
        "top_n" => {
            return Err(value_error(
                "filter operator <FilterOperator.TOP_N: 'top_n'> has no exact query translation",
            ));
        }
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
    let mut sources: BTreeSet<String> = BTreeSet::new();
    let mut projections: Vec<(String, Resolved)> = Vec::new();
    let mut sort_by: Vec<(Result<Resolved, &str>, &'static str)> = Vec::new();
    for binding in visual.bindings {
        let mut expression = lookup.resolve(&binding.field_name, &mut sources, work)?;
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
    if projections.is_empty() {
        return Ok(Value::Null);
    }
    let mut filters: Vec<Value> = Vec::new();
    let page_conditions = interaction.pages.iter().flat_map(|(id, conditions)| {
        conditions
            .iter()
            .filter(move |condition| id == page_id || condition.scope == "workbook")
    });
    for condition in interaction.global_filters.iter().chain(page_conditions) {
        work.tick()?;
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
        let operator = query_operator(&condition.operator)?;
        let expression = lookup.resolve_field(&condition.target_field, &mut sources, work)?;
        filters.push(predicate(operator, &expression, &condition.values)?);
    }
    let mut flags = Vec::with_capacity(projections.len());
    let mut grouped = false;
    for (_, expression) in &projections {
        let flag = lookup.is_aggregated(expression, work)?;
        grouped |= flag;
        flags.push(flag);
    }
    let mut sorts: Vec<Value> = Vec::with_capacity(sort_by.len());
    for (target, direction) in sort_by {
        let expression = match target {
            Ok(expression) => expression,
            Err(name) => {
                let expression = lookup.resolve(name, &mut sources, work)?;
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
    if sources.is_empty() && lookup.model.entities.len() == 1 {
        sources.insert(lookup.model.entities[0].name.clone());
    }
    let Some(from) = dataviz_render_plan::query_source(&sources, grouped, &lookup.model.lookups)
    else {
        return Err(value_error(
            "visual query requires exactly one unambiguous entity; cross-source joins are not inferred",
        ));
    };
    if from.is_empty() {
        return Err(value_error("from_datasource es obligatorio"));
    }
    let select: Vec<Value> = projections
        .iter()
        .map(|(alias, expression)| json!({"expression":expression.to_json(),"alias":alias}))
        .collect();
    let group_by: Vec<Value> = projections
        .iter()
        .zip(&flags)
        .filter(|(_, flag)| !**flag)
        .map(|((_, expression), _)| expression.to_json())
        .collect();
    Ok(dataviz_render_plan::initial_window(
        json!({
            "from_datasource": from,
            "select": select,
            "filters": filters,
            "group_by": group_by,
            "sort_by": sorts,
            "limit": visual.limit,
            "parameters": {},
            "selections": []
        }),
        visual.reduction,
    ))
}
