use crate::errors::*;
use chrono::NaiveDate;
use dataviz_relative_date as rd;
use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields, remote = "Self")]
pub struct Expression {
    pub kind: String,
    pub value: Value,
    pub data_type: String,
    pub name: String,
    pub entity: String,
    pub op: String,
    pub distinct: bool,
    pub children: Vec<Expression>,
}
impl<'de> Deserialize<'de> for Expression {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut expression = Self::deserialize(deserializer)?;
        if expression.kind == "agg" && expression.name == "count" && expression.distinct {
            expression.name = "count_distinct".into();
            expression.distinct = false;
        }
        Ok(expression)
    }
}
impl Serialize for Expression {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, serializer)
    }
}
impl Default for Expression {
    fn default() -> Self {
        Self {
            kind: String::new(),
            value: Value::Null,
            data_type: "unknown".into(),
            name: String::new(),
            entity: String::new(),
            op: String::new(),
            distinct: false,
            children: Vec::new(),
        }
    }
}
impl Expression {
    pub fn field(name: &str) -> Self {
        Self {
            kind: "field_ref".into(),
            name: name.into(),
            ..Default::default()
        }
    }
    pub(crate) fn check_distinct(&self) -> ServiceResult<()> {
        if self.distinct
            && self.kind == "agg"
            && !matches!(self.name.as_str(), "count" | "count_distinct")
        {
            return Err(ServiceError::new(
                format!(
                    "Only 'count' accepts 'distinct'; '{}' cannot skip repeated values.",
                    self.name
                ),
                422,
                "UNSUPPORTED_QUERY",
            ));
        }
        Ok(())
    }
    pub(crate) fn walk(&self, visit: &mut impl FnMut(&Self)) {
        visit(self);
        for e in &self.children {
            e.walk(visit)
        }
    }
    pub(crate) fn fields(&self) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        self.walk(&mut |e| {
            if e.kind == "field_ref" {
                names.insert(e.name.clone());
            }
        });
        names
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectItem {
    pub expression: Expression,
    #[serde(default)]
    pub alias: String,
}
impl SelectItem {
    pub(crate) fn name(&self) -> &str {
        if self.alias.is_empty()
            && matches!(self.expression.kind.as_str(), "field_ref" | "measure_ref")
        {
            &self.expression.name
        } else {
            &self.alias
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Predicate {
    pub op: String,
    pub expression: Expression,
    #[serde(default)]
    pub values: Vec<Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub context: bool,
}
fn asc() -> String {
    "asc".into()
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SortKey {
    pub expression: Expression,
    #[serde(default = "asc")]
    pub direction: String,
}
fn owned<'a>(entity: &'a str, owner: &'a str) -> &'a str {
    if entity.is_empty() { owner } else { entity }
}
pub(crate) fn same(left: &Expression, right: &Expression, owner: &str) -> bool {
    left == right
        || (left.kind == "field_ref"
            && right.kind == "field_ref"
            && left.name == right.name
            && owned(&left.entity, owner) == owned(&right.entity, owner))
}
fn reads_key(e: &Expression, key: &Expression, owner: &str) -> bool {
    same(e, key, owner)
        || (e.kind == "measure_ref" && key.kind == "measure_ref" && e.name == key.name)
        || e.children.iter().any(|child| reads_key(child, key, owner))
}
pub(crate) const MAX_FACTS: usize = 8;
#[derive(Default, Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QuerySpec {
    #[cfg(test)]
    #[serde(skip)]
    pub(crate) force_correlated: bool,
    pub from_datasource: String,
    pub select: Vec<SelectItem>,
    pub filters: Vec<Predicate>,
    pub group_by: Vec<Expression>,
    pub sort_by: Vec<SortKey>,
    pub limit: Option<usize>,
    pub parameters: BTreeMap<String, Value>,
    pub selections: Vec<Predicate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub facts: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub omit_blank_rows: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub blanks_as_zero: bool,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Field {
    pub name: String,
    #[serde(default)]
    pub source_column: Option<String>,
    #[serde(default)]
    pub data_type: String,
    #[serde(default)]
    pub is_key: bool,
    pub expression: Option<Expression>,
}
impl Field {
    pub(crate) fn physical(&self) -> &str {
        self.source_column
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.name)
    }
}
#[derive(Clone, Debug, Deserialize)]
pub struct Entity {
    pub name: String,
    pub fields: Vec<Field>,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Policy {
    pub entity: String,
    pub expression: Expression,
    #[serde(default)]
    pub roles: BTreeSet<String>,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Metric {
    pub name: String,
    #[serde(default)]
    pub entity: String,
    pub expression: Expression,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Parameter {
    pub name: String,
    pub default_value: Value,
}
fn many_to_one() -> String {
    "many_to_one".into()
}
fn yes() -> bool {
    true
}
fn exact() -> String {
    "exact".into()
}
#[derive(Clone, Debug, Deserialize)]
pub struct Relationship {
    pub from_entity: String,
    pub from_fields: Vec<String>,
    pub to_entity: String,
    pub to_fields: Vec<String>,
    #[serde(default = "many_to_one")]
    pub cardinality: String,
    #[serde(default)]
    pub cross_filter: String,
    #[serde(default = "yes")]
    pub active: bool,
    #[serde(default = "exact")]
    pub join_key_mode: String,
}
impl Relationship {
    fn has_one_key(&self) -> bool {
        self.cardinality == "many_to_one"
            && self.from_fields.len() == 1
            && self.to_fields.len() == 1
            && self.join_key_mode != "date_part"
    }
    pub(crate) fn direction(&self) -> &str {
        match (self.cross_filter.as_str(), self.cardinality.as_str()) {
            ("", "many_to_many") => "both",
            ("", _) => "single",
            (given, _) => given,
        }
    }
}
#[derive(Default, Clone, Debug, Deserialize)]
#[serde(default)]
pub struct SemanticModel {
    pub entities: Vec<Entity>,
    pub relationships: Vec<Relationship>,
    pub metrics: Vec<Metric>,
    pub parameters: Vec<Parameter>,
    pub rls_intents: Vec<Policy>,
    #[serde(skip)]
    pub(crate) derived: std::collections::BTreeMap<(String, String), Expression>,
}
impl SemanticModel {
    pub(crate) fn entity(&self, name: &str) -> Option<&Entity> {
        self.entities.iter().find(|e| e.name == name)
    }
    fn bridges(&self, table: &str, two_way: bool) -> BTreeSet<&str> {
        let links = |other: &str| {
            self.relationships
                .iter()
                .filter(|edge| edge.active)
                .map(|edge| [edge.from_entity.as_str(), edge.to_entity.as_str()])
                .filter(|ends| ends.contains(&table) && ends.contains(&other))
                .count()
        };
        self.relationships
            .iter()
            .filter(|edge| {
                edge.active
                    && edge.from_entity == table
                    && edge.has_one_key()
                    && (!two_way || edge.direction() == "both")
                    && links(&edge.to_entity) == 1
            })
            .map(|edge| edge.to_entity.as_str())
            .collect()
    }
    pub(crate) fn is_bridged(&self, fact: &str, entity: &str) -> bool {
        let shared = self.bridges(entity, true);
        self.bridges(fact, false).intersection(&shared).count() == 1
    }
    pub(crate) fn field(&self, entity: &str, name: &str) -> Option<&Field> {
        self.entity(entity)?.fields.iter().find(|f| f.name == name)
    }
}
impl QuerySpec {
    pub(crate) fn omitted_when_blank(&self) -> Vec<usize> {
        if !self.omit_blank_rows || self.group_by.is_empty() {
            return Vec::new();
        }
        self.measures()
            .into_iter()
            .filter(|&index| {
                let item = &self.select[index];
                !(item.alias == "__format_color"
                    && item.expression.kind == "measure_ref"
                    && item.expression.name != item.alias)
            })
            .collect()
    }
    pub(crate) fn measures(&self) -> Vec<usize> {
        let source = &self.from_datasource;
        self.select
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                !item.name().starts_with("__sort_")
                    && !self
                        .group_by
                        .iter()
                        .any(|key| same(key, &item.expression, source))
            })
            .map(|(index, _)| index)
            .collect()
    }
    pub(crate) fn validate(&self) -> ServiceResult<()> {
        if self.from_datasource.is_empty()
            || self
                .sort_by
                .iter()
                .any(|s| !matches!(s.direction.as_str(), "asc" | "desc"))
        {
            return Err(unsupported());
        }
        let facts = self.facts.iter().collect::<BTreeSet<_>>();
        if !facts.is_empty()
            && (!(2..=MAX_FACTS).contains(&self.facts.len())
                || facts.len() != self.facts.len()
                || self.facts[0] != self.from_datasource
                || self.select.is_empty())
        {
            return Err(ServiceError::new(
                "query.facts must list 2 to 8 different tables, starting with from_datasource.",
                422,
                "UNSUPPORTED_QUERY",
            ));
        }
        for p in self.filters.iter().chain(&self.selections) {
            if p.values.len() > 4096 {
                return Err(input("Query compiler operand budget exceeded."));
            }
            let count = match p.op.as_str() {
                "is_null" | "is_not_null" => 0,
                "between" => 2,
                "relative_date" => 4,
                "in" | "not_in" if !p.values.is_empty() => continue,
                _ => 1,
            };
            if p.values.len() != count {
                return Err(unsupported());
            }
        }
        let mut pending = self
            .select
            .iter()
            .map(|s| &s.expression)
            .chain(
                self.filters
                    .iter()
                    .chain(&self.selections)
                    .map(|p| &p.expression),
            )
            .chain(&self.group_by)
            .chain(self.sort_by.iter().map(|s| &s.expression))
            .map(|e| (e, 1))
            .collect::<Vec<_>>();
        let mut n = 0;
        while let Some((e, d)) = pending.pop() {
            n += 1;
            if n > 4096 || d > 64 {
                return Err(input("Expression AST exceeds query budget."));
            }
            if matches!(
                e.kind.as_str(),
                "field_ref" | "measure_ref" | "parameter_ref" | "literal" | "principal"
            ) && !e.children.is_empty()
            {
                return Err(unsupported());
            }
            e.check_distinct()?;
            pending.extend(e.children.iter().map(|c| (c, d + 1)))
        }
        Ok(())
    }
    pub fn sort_by_outputs(&mut self) {
        for k in &mut self.sort_by {
            let mut candidates = self.select.iter().filter(|s| s.expression == k.expression);
            if let Some(s) = candidates.next()
                && candidates.next().is_none()
                && !s.name().is_empty()
                && self.select.iter().filter(|x| x.name() == s.name()).count() == 1
                && !self.select.iter().any(|x| {
                    matches!(x.expression.kind.as_str(), "field_ref" | "measure_ref")
                        && x.expression.name == s.name()
                        && x.name() != s.name()
                })
            {
                k.expression = Expression::field(s.name())
            }
        }
    }
    pub(crate) fn check_sort_names(&self, model: &SemanticModel) -> ServiceResult<()> {
        for key in &self.sort_by {
            if !matches!(key.expression.kind.as_str(), "field_ref" | "measure_ref") {
                continue;
            }
            let name = key.expression.name.as_str();
            let mut named = self
                .select
                .iter()
                .filter(|item| item.name() == name)
                .map(|item| &item.expression);
            let Some(first) = named.next() else {
                continue;
            };
            if named.any(|other| !same(first, other, &self.from_datasource)) {
                return Err(ServiceError::new(
                    format!(
                        "Several selected values are named '{name}'; give each one an alias to sort by it."
                    ),
                    422,
                    "UNSUPPORTED_QUERY",
                ));
            }
            let entity = key.expression.entity.as_str();
            if key.expression.kind == "field_ref"
                && model.field(entity, name).is_some()
                && !reads_key(first, &key.expression, &self.from_datasource)
            {
                return Err(ServiceError::new(
                    format!(
                        "The query sorts by '{entity}.{name}', but its value '{name}' comes from something else; select '{entity}.{name}' with its own alias to sort by it."
                    ),
                    422,
                    "UNSUPPORTED_QUERY",
                ));
            }
        }
        Ok(())
    }
    pub(crate) fn project_sort_keys(&mut self, model: &SemanticModel) -> usize {
        self.sort_by_outputs();
        let visible = self.select.len();
        if self.group_by.is_empty() || visible == 0 {
            return 0;
        }
        for (index, key) in self.sort_by.iter_mut().enumerate() {
            let hidden = match key.expression.kind.as_str() {
                "lod" | "agg" => true,
                "measure_ref" => {
                    let metric = model.metrics.iter().any(|m| m.name == key.expression.name);
                    self.select
                        .iter()
                        .filter(|item| item.name() == key.expression.name)
                        .all(|item| metric && !reads_key(&item.expression, &key.expression, ""))
                }
                _ => false,
            };
            if hidden {
                let alias = format!("__sort_{index}");
                let expression = std::mem::replace(&mut key.expression, Expression::field(&alias));
                self.select.push(SelectItem { expression, alias });
            }
        }
        self.select.len() - visible
    }
    pub fn has_relative_dates(&self) -> bool {
        self.filters
            .iter()
            .chain(&self.selections)
            .any(|p| p.op == "relative_date")
    }
    pub fn expand_relative_dates(
        &mut self,
        model: &SemanticModel,
        anchor: NaiveDate,
    ) -> ServiceResult<()> {
        if !self.has_relative_dates() {
            return Ok(());
        }
        let fields = model
            .entities
            .iter()
            .flat_map(|e| {
                e.fields.iter().map(move |f| rd::Field {
                    entity: &e.name,
                    name: &f.name,
                    data_type: &f.data_type,
                    physical: f.expression.is_none(),
                })
            })
            .collect();
        let bad = || ServiceError::bad_request(rd::INVALID);
        let mut pending = Vec::new();
        for p in self
            .filters
            .iter()
            .chain(&self.selections)
            .filter(|p| p.op == "relative_date")
        {
            let [dir, count, unit, include] = p.values.as_slice() else {
                return Err(bad());
            };
            let e = &p.expression;
            pending.push(rd::Pending {
                target: (e.kind == "field_ref").then_some(rd::Target {
                    entity: &e.entity,
                    name: &e.name,
                }),
                direction: dir.as_str().ok_or_else(bad)?,
                count: count.as_i64().ok_or_else(bad)?,
                unit: unit.as_str().ok_or_else(bad)?,
                end: match include {
                    Value::Bool(today) => rd::End::IncludeToday(*today),
                    value => rd::End::LastPeriod(value.as_i64().ok_or_else(bad)?),
                },
            })
        }
        let query = rd::Query {
            source: &self.from_datasource,
            clauses: [
                self.select.len(),
                self.filters.len(),
                self.group_by.len(),
                self.sort_by.len(),
                self.selections.len(),
            ],
            pending,
        };
        let mut bounds = rd::expand(Some(&rd::Model { fields }), Some(anchor), &[query])
            .map_err(|r| match r {
                rd::Rejection::Clauses => {
                    input("Resolved relative date filters exceed the query predicate budget.")
                }
                rd::Rejection::UnknownField => ServiceError::bad_request(
                    "Relative date filters require a physical date or datetime field.",
                ),
                rd::Rejection::OutOfRange => ServiceError::bad_request(rd::OUT_OF_RANGE),
                _ => bad(),
            })?
            .into_iter()
            .flatten();
        for list in [&mut self.filters, &mut self.selections] {
            for p in std::mem::take(list) {
                if p.op != "relative_date" {
                    list.push(p);
                    continue;
                }
                let (a, b) = bounds.next().ok_or_else(bad)?;
                for (op, d) in [("gte", a), ("lt", b)] {
                    list.push(Predicate {
                        context: p.context,
                        op: op.into(),
                        expression: p.expression.clone(),
                        values: vec![json!(d.to_string())],
                    })
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct QueryPolicy {
    pub allowed_datasources: BTreeSet<String>,
    pub allowed_fields: BTreeSet<String>,
    pub denied_fields: BTreeSet<String>,
    pub max_limit: Option<usize>,
    pub default_limit: Option<usize>,
    pub require_non_empty_select: bool,
    pub reject_raw_expressions: bool,
}
impl Default for QueryPolicy {
    fn default() -> Self {
        Self {
            allowed_datasources: BTreeSet::new(),
            allowed_fields: BTreeSet::new(),
            denied_fields: BTreeSet::new(),
            max_limit: None,
            default_limit: None,
            require_non_empty_select: false,
            reject_raw_expressions: true,
        }
    }
}
pub struct PlannedQuery {
    pub query: QuerySpec,
    pub applied: Vec<String>,
}
pub fn plan_query(mut q: QuerySpec, policy: &QueryPolicy) -> ServiceResult<PlannedQuery> {
    q.validate()?;
    if !policy.allowed_fields.is_disjoint(&policy.denied_fields)
        || matches!((policy.default_limit,policy.max_limit),(Some(d),Some(m)) if d>m)
    {
        return Err(ServiceError::bad_request("Invalid query policy"));
    }
    fn add(e: &Expression, n: &mut Vec<Value>) -> usize {
        let children = e.children.iter().map(|c| add(c, n)).collect::<Vec<_>>();
        let i = n.len();
        n.push(json!([e.kind, e.name, e.entity, children]));
        i
    }
    let mut n = Vec::new();
    let select = q
        .select
        .iter()
        .map(|s| json!([s.alias, add(&s.expression, &mut n)]))
        .collect::<Vec<_>>();
    let filters = q
        .filters
        .iter()
        .map(|p| add(&p.expression, &mut n))
        .collect::<Vec<_>>();
    let selections = q
        .selections
        .iter()
        .map(|p| add(&p.expression, &mut n))
        .collect::<Vec<_>>();
    let group = q
        .group_by
        .iter()
        .map(|e| add(e, &mut n))
        .collect::<Vec<_>>();
    let raw =
        vec![
            Vec::<String>::new();
            1 + select.len() + filters.len() + selections.len() + group.len() + q.sort_by.len()
        ];
    let mut request = json!({"protocol":dataviz_service_query_planner::PROTOCOL,"op":"plan","nodes":n,"raw_attributes":raw,"policy":policy,"from_datasource":q.from_datasource,"limit":q.limit,"select":select,"filters":filters,"selections":selections,"group_by":group});
    let mut reply = Value::Null;
    for source in q.facts.iter().skip(1).rev().chain([&q.from_datasource]) {
        request["from_datasource"] = json!(source);
        reply = serde_json::from_slice(&dataviz_service_query_planner::run(
            &serde_json::to_vec(&request).map_err(|_| unsupported())?,
        ))
        .map_err(|_| unsupported())?;
        if reply["status"] == "policy_violation" {
            return Err(ServiceError::new(
                reply["message"]
                    .as_str()
                    .unwrap_or("Query policy violation"),
                403,
                "POLICY_VIOLATION",
            ));
        }
        if reply["status"] != "ok" {
            return Err(unsupported());
        }
    }
    q.limit =
        serde_json::from_value(reply["result"]["limit"].clone()).map_err(|_| unsupported())?;
    Ok(PlannedQuery {
        query: q,
        applied: serde_json::from_value(reply["result"]["applied"].clone())
            .map_err(|_| unsupported())?,
    })
}
