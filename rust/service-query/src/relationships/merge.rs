use super::{
    MAX_DEPTH, MAX_NODES, Plan,
    blend::{is_blend, refused},
    resolve,
};
use crate::{
    DatasetManifest,
    errors::*,
    model::*,
    rls::Access,
    sql::{Bindings, Sql, output},
};
use dataviz_dataset_snapshot::{PhysicalField, PhysicalType};
use dataviz_service_core::ServiceResult;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

const COMBINATIONS: [&str; 8] = [
    "total",
    "largest",
    "smallest",
    "mean",
    "multiple_round",
    "fixed_text",
    "rank_listed",
    "unavailable",
];
const FILTERS: [&str; 8] = [
    "replace_filter",
    "add_filter",
    "reset_filter",
    "selected_filter",
    "remove_filter",
    "restore_filter",
    "all_selected",
    "year_to_date",
];

#[derive(Clone)]
pub(crate) struct Part {
    plan: Plan,
    model: Option<Arc<SemanticModel>>,
    foreign: bool,
    columns: Vec<usize>,
}

#[derive(Clone)]
struct Column {
    fact: usize,
    expression: Expression,
    counts: bool,
}

struct Reach {
    lookups: BTreeSet<String>,
    filters: BTreeSet<String>,
}

type Link = [(String, String); 2];

struct Fact {
    name: String,
    links: Vec<Link>,
    model: Option<Arc<SemanticModel>>,
}

fn link(e: &Expression) -> ServiceResult<Option<Link>> {
    if e.kind != "modify" || e.name != "use_relationship" {
        return Ok(None);
    }
    match e.children.as_slice() {
        [_, from, to]
            if [from, to]
                .iter()
                .all(|end| end.kind == "field_ref" && !end.entity.is_empty()) =>
        {
            Ok(Some(
                [from, to].map(|end| (end.entity.clone(), end.name.clone())),
            ))
        }
        _ => Err(unsupported()),
    }
}

fn has_links(e: &Expression, model: &SemanticModel, seen: &mut BTreeSet<String>) -> bool {
    if e.kind == "modify" && e.name == "use_relationship" {
        return true;
    }
    if e.kind == "measure_ref" && seen.insert(e.name.clone()) {
        let metric = model.metrics.iter().find(|metric| metric.name == e.name);
        return metric.is_some_and(|metric| has_links(&metric.expression, model, seen));
    }
    e.children.iter().any(|child| has_links(child, model, seen))
}

pub(super) fn switches_links(model: &SemanticModel, q: &QuerySpec) -> bool {
    q.select
        .iter()
        .map(|item| &item.expression)
        .chain(q.filters.iter().chain(&q.selections).map(|p| &p.expression))
        .any(|e| has_links(e, model, &mut BTreeSet::new()))
}

fn relinked(model: &SemanticModel, links: &[Link]) -> ServiceResult<SemanticModel> {
    if !model.rls_intents.is_empty() {
        return Err(refused(
            "A measure that switches relationships cannot be combined with row-level security.",
        ));
    }
    let mut model = model.clone();
    for link in links {
        let joins = |edge: &Relationship| {
            let [Some(from), Some(to)] = [&edge.from_fields, &edge.to_fields]
                .map(|fields| fields.first().filter(|_| fields.len() == 1))
            else {
                return false;
            };
            let ends = [(&edge.from_entity, from), (&edge.to_entity, to)];
            let given = link.each_ref().map(|(entity, field)| (entity, field));
            ends == given || ends == [given[1], given[0]]
        };
        let chosen =
            model.relationships.iter().position(joins).ok_or_else(|| {
                refused("The relationship that a measure uses is not in the model.")
            })?;
        for (index, edge) in model.relationships.iter_mut().enumerate() {
            let ends = [&edge.from_entity, &edge.to_entity];
            if index == chosen {
                edge.active = true;
            } else if link.iter().all(|(entity, _)| ends.contains(&entity)) {
                edge.active = false;
            }
        }
    }
    Ok(model)
}

pub(super) fn reached(
    model: &SemanticModel,
    fact: &str,
    lookups: bool,
    two_way: bool,
) -> BTreeSet<String> {
    let mut found = BTreeSet::from([fact.to_owned()]);
    let mut pending = vec![fact.to_owned()];
    while let Some(entity) = pending.pop() {
        for edge in model.relationships.iter().filter(|edge| edge.active) {
            let one_source = matches!(edge.cardinality.as_str(), "one_to_one" | "one_to_many");
            let one_target = matches!(edge.cardinality.as_str(), "one_to_one" | "many_to_one");
            let both =
                edge.direction() == "both" || (two_way && edge.cardinality == "many_to_many");
            for (from, to, allowed, unique) in [
                (
                    &edge.from_entity,
                    &edge.to_entity,
                    both || one_target || !one_source,
                    one_target,
                ),
                (
                    &edge.to_entity,
                    &edge.from_entity,
                    both || one_source,
                    one_source,
                ),
            ] {
                if *from == entity && allowed && (unique || !lookups) && found.insert(to.clone()) {
                    pending.push(to.clone());
                }
            }
        }
    }
    found
}

struct Wrap {
    expression: Expression,
    owner: String,
    links: usize,
}

struct Splitter<'a> {
    model: &'a SemanticModel,
    query: &'a QuerySpec,
    facts: Vec<Fact>,
    links: Vec<Link>,
    reach: Vec<Reach>,
    alone: BTreeSet<String>,
    columns: Vec<Column>,
    budget: usize,
}
impl Splitter<'_> {
    fn spend(&mut self, depth: usize) -> ServiceResult<()> {
        if depth > MAX_DEPTH || self.budget == 0 {
            return Err(input("Expression AST exceeds query budget."));
        }
        self.budget -= 1;
        Ok(())
    }
    fn metric(&self, name: &str) -> ServiceResult<Metric> {
        self.model
            .metrics
            .iter()
            .find(|metric| metric.name == name)
            .cloned()
            .ok_or_else(unsupported)
    }
    fn collect(
        &mut self,
        e: &Expression,
        owner: &str,
        found: &mut BTreeSet<String>,
        depth: usize,
    ) -> ServiceResult<()> {
        self.spend(depth)?;
        if is_blend(e) {
            return Err(refused(
                "Blended values cannot be combined with measures of several fact tables.",
            ));
        }
        match e.kind.as_str() {
            "measure_ref" => {
                let metric = self.metric(&e.name)?;
                let owner = owned(&metric.entity, owner);
                return self.collect(&metric.expression, owner, found, depth + 1);
            }
            "field_ref" => {
                let entity = owned(&e.entity, owner);
                found.insert(entity.to_owned());
                let calculated = self
                    .model
                    .field(entity, &e.name)
                    .and_then(|field| field.expression.clone());
                return match calculated {
                    Some(expression) => self.collect(&expression, entity, found, depth + 1),
                    None => Ok(()),
                };
            }
            "set_membership" | "lookup_map" => {
                found.insert(owner.to_owned());
                return Ok(());
            }
            _ => {}
        }
        let mut read = BTreeSet::new();
        let own = link(e)?.map_or(e.children.len(), |_| 1);
        for child in &e.children[..own] {
            self.collect(child, owner, &mut read, depth + 1)?;
        }
        let named = match e.kind.as_str() {
            "agg" => !e.entity.is_empty() || read.is_empty(),
            "modify" => {
                !e.entity.is_empty()
                    && matches!(
                        e.name.as_str(),
                        "average_rows" | "prior_in_partition" | "table_values"
                    )
            }
            _ => false,
        };
        if named {
            read.insert(owned(&e.entity, owner).to_owned());
        }
        found.append(&mut read);
        Ok(())
    }
    fn reads(&mut self, e: &Expression, owner: &str) -> ServiceResult<BTreeSet<String>> {
        let mut found = BTreeSet::new();
        self.collect(e, owner, &mut found, 1)?;
        Ok(found)
    }
    fn home(&self, read: &BTreeSet<String>) -> Option<usize> {
        let covers = |reach: &Reach| {
            read.difference(&self.alone)
                .all(|entity| reach.lookups.contains(entity))
        };
        let covered = |own: bool| {
            self.facts
                .iter()
                .zip(&self.reach)
                .position(|(fact, reach)| {
                    fact.links == self.links && (!own || read.contains(&fact.name)) && covers(reach)
                })
        };
        covered(true).or_else(|| covered(false))
    }
    fn sums_another_fact(
        &mut self,
        e: &Expression,
        owner: &str,
        fact: usize,
        depth: usize,
    ) -> ServiceResult<bool> {
        self.spend(depth)?;
        if e.kind == "measure_ref" {
            let metric = self.metric(&e.name)?;
            let owner = owned(&metric.entity, owner);
            return self.sums_another_fact(&metric.expression, owner, fact, depth + 1);
        }
        if e.kind == "agg" {
            let read = self.reads(e, owner)?;
            return Ok(self
                .home(&read)
                .is_some_and(|home| home != fact && read.contains(&self.facts[home].name)));
        }
        for child in &e.children {
            if self.sums_another_fact(child, owner, fact, depth + 1)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn qualified(&mut self, e: &Expression, owner: &str, fact: usize) -> ServiceResult<Expression> {
        if owner == self.facts[fact].name {
            return Ok(e.clone());
        }
        let mut out = e.clone();
        match e.kind.as_str() {
            "field_ref" => out.entity = owned(&e.entity, owner).to_owned(),
            "measure_ref" if self.metric(&e.name)?.entity.is_empty() => {
                return Err(refused(
                    "A measure of several fact tables must name the table it belongs to.",
                ));
            }
            "set_membership" | "lookup_map" => {
                return Err(refused(
                    "Groups of values cannot be combined with measures of several fact tables.",
                ));
            }
            "agg" if e.entity.is_empty() && e.fields().is_empty() => out.entity = owner.to_owned(),
            _ => {}
        }
        for child in &mut out.children {
            *child = self.qualified(child, owner, fact)?;
        }
        Ok(out)
    }
    fn counts(&self, e: &Expression) -> ServiceResult<bool> {
        let mut e = e.clone();
        for _ in 0..MAX_DEPTH {
            e = match e.kind.as_str() {
                "measure_ref" => self.metric(&e.name)?.expression,
                "modify" if FILTERS.contains(&e.name.as_str()) && !e.children.is_empty() => {
                    e.children.swap_remove(0)
                }
                kind => {
                    return Ok(
                        kind == "agg" && matches!(e.name.as_str(), "count" | "count_distinct")
                    );
                }
            };
        }
        Ok(false)
    }
    fn part(
        &mut self,
        e: &Expression,
        owner: &str,
        fact: usize,
        wraps: &[Wrap],
    ) -> ServiceResult<Expression> {
        let mut expression = self.qualified(e, owner, fact)?;
        for Wrap {
            expression: wrap,
            owner,
            links,
        } in wraps.iter().rev()
        {
            let mut read = BTreeSet::new();
            for child in wrap.children.iter().skip(1) {
                self.collect(child, owner, &mut read, 1)?;
                if *links < self.links.len() && self.totals(child, owner, fact)? {
                    return Err(refused(
                        "A filter that totals the rows of a table cannot be combined with another relationship of that table.",
                    ));
                }
            }
            let read: BTreeSet<_> = read.difference(&self.alone).cloned().collect();
            let reach = &self.reach[fact];
            if !read.is_subset(&reach.lookups) {
                if read.is_disjoint(&reach.filters) {
                    continue;
                }
                return Err(self.partly(&read, fact));
            }
            let mut next = self.qualified(wrap, owner, fact)?;
            next.children[0] = expression;
            expression = next;
        }
        let known = self
            .columns
            .iter()
            .position(|column| column.fact == fact && column.expression == expression);
        let index = match known {
            Some(index) => index,
            None => {
                let counts = self.counts(&expression)?;
                self.columns.push(Column {
                    fact,
                    expression,
                    counts,
                });
                self.columns.len() - 1
            }
        };
        Ok(Expression::field(&format!("__part_{index}")))
    }
    fn totals(&mut self, e: &Expression, owner: &str, fact: usize) -> ServiceResult<bool> {
        if matches!(e.kind.as_str(), "agg" | "modify" | "measure_ref") {
            let read = self.reads(e, owner)?;
            return Ok(read.contains(&self.facts[fact].name));
        }
        for child in &e.children {
            if self.totals(child, owner, fact)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn partly(&self, read: &BTreeSet<String>, fact: usize) -> dataviz_service_core::ServiceError {
        let names: Vec<_> = read.iter().map(|name| format!("'{name}'")).collect();
        refused(&format!(
            "A filter over {} cannot be applied exactly to '{}'.",
            names.join(", "),
            self.facts[fact].name
        ))
    }
    fn split(
        &mut self,
        e: &Expression,
        owner: &str,
        wraps: &mut Vec<Wrap>,
        depth: usize,
    ) -> ServiceResult<Expression> {
        self.spend(depth)?;
        let read = self.reads(e, owner)?;
        if read.is_empty() {
            return resolve(
                e,
                owner,
                self.model,
                &self.query.parameters,
                &mut self.budget,
                (depth, false),
            );
        }
        if let Some(link) = link(e)? {
            self.links.push(link);
            let split = self.split(&e.children[0], owner, wraps, depth + 1);
            self.links.pop();
            return split;
        }
        if !has_links(e, self.model, &mut BTreeSet::new())
            && let Some(fact) = self.home(&read)
            && !self.sums_another_fact(e, owner, fact, depth)?
        {
            return self.part(e, owner, fact, wraps);
        }
        let name = e.name.as_str();
        match e.kind.as_str() {
            "measure_ref" => {
                let metric = self.metric(name)?;
                let owner = owned(&metric.entity, owner);
                self.split(&metric.expression, owner, wraps, depth + 1)
            }
            "modify" if FILTERS.contains(&name) && !e.children.is_empty() => {
                wraps.push(Wrap {
                    expression: e.clone(),
                    owner: owner.to_owned(),
                    links: self.links.len(),
                });
                let split = self.split(&e.children[0], owner, wraps, depth + 1);
                wraps.pop();
                split
            }
            "binary" | "unary" | "func" | "conditional" | "modify"
                if e.kind != "modify" || COMBINATIONS.contains(&name) =>
            {
                let mut out = e.clone();
                for child in &mut out.children {
                    *child = self.split(child, owner, wraps, depth + 1)?;
                }
                Ok(out)
            }
            _ => {
                let names: Vec<_> = read.iter().map(|name| format!("'{name}'")).collect();
                Err(refused(&format!(
                    "One calculation reads rows of {} together; each fact table must be aggregated on its own.",
                    names.join(", ")
                )))
            }
        }
    }
}

fn owned<'a>(entity: &'a str, owner: &'a str) -> &'a str {
    if entity.is_empty() { owner } else { entity }
}
fn group(index: usize) -> Expression {
    Expression::field(&format!("__group_{index}"))
}
pub(super) fn changes_filters(e: &Expression) -> bool {
    let mut found = false;
    e.walk(&mut |e| {
        found |= match e.kind.as_str() {
            "modify" => !COMBINATIONS.contains(&e.name.as_str()),
            "lod" | "window" => true,
            _ => false,
        }
    });
    found
}
fn literal(value: Value) -> Expression {
    Expression {
        kind: "literal".into(),
        value,
        ..Default::default()
    }
}
fn joined(kind: &str, op: &str, children: Vec<Expression>) -> Expression {
    Expression {
        kind: kind.into(),
        op: op.into(),
        children,
        ..Default::default()
    }
}
fn present(measures: &[Expression]) -> Option<Predicate> {
    let test = measures
        .iter()
        .map(|measure| joined("binary", "eq", vec![measure.clone(), literal(Value::Null)]))
        .reduce(|left, right| joined("binary", "and", vec![left, right]))?;
    Some(Predicate {
        op: "is_not_null".into(),
        expression: joined(
            "conditional",
            "",
            vec![test, literal(Value::Null), literal(json!(1))],
        ),
        values: Vec::new(),
        context: false,
    })
}

type Chains = Vec<(Vec<Link>, BTreeSet<String>)>;

fn chains(
    splitter: &mut Splitter<'_>,
    e: &Expression,
    owner: &str,
    depth: usize,
    found: &mut Chains,
) -> ServiceResult<()> {
    splitter.spend(depth)?;
    if !has_links(e, splitter.model, &mut BTreeSet::new()) {
        let read = splitter.reads(e, owner)?;
        match found.iter_mut().find(|(links, _)| *links == splitter.links) {
            Some((_, known)) => known.extend(read),
            None => found.push((splitter.links.clone(), read)),
        }
        return Ok(());
    }
    if e.kind == "measure_ref" {
        let metric = splitter.metric(&e.name)?;
        let owner = owned(&metric.entity, owner);
        return chains(splitter, &metric.expression, owner, depth + 1, found);
    }
    if let Some(link) = link(e)? {
        splitter.links.push(link);
        let result = chains(splitter, &e.children[0], owner, depth + 1, found);
        splitter.links.pop();
        return result;
    }
    let own = if e.kind == "modify" && FILTERS.contains(&e.name.as_str()) {
        1
    } else {
        e.children.len()
    };
    for child in e.children.iter().take(own) {
        chains(splitter, child, owner, depth + 1, found)?;
    }
    Ok(())
}

fn linked_facts(splitter: &mut Splitter<'_>, base: &str) -> ServiceResult<Vec<Fact>> {
    let (model, q) = (splitter.model, splitter.query);
    let mut found = Chains::new();
    for e in q
        .select
        .iter()
        .map(|item| &item.expression)
        .chain(
            q.filters
                .iter()
                .chain(&q.selections)
                .map(|p| &p.expression)
                .filter(|e| matches!(e.kind.as_str(), "measure_ref" | "agg" | "modify")),
        )
        .filter(|e| !q.group_by.iter().any(|key| same(key, e, base)))
    {
        chains(splitter, e, base, 1, &mut found)?;
    }
    found.retain(|(_, read)| !read.is_empty());
    found.sort_by_key(|(links, _)| links.len());
    let mut names = q.facts.clone();
    if names.is_empty() {
        names.push(base.to_owned());
        let near = reached(model, base, true, false);
        let far = found.iter().flat_map(|(_, read)| read.difference(&near));
        names.extend(
            far.filter(|name| !splitter.alone.contains(*name))
                .cloned()
                .collect::<BTreeSet<_>>(),
        );
    }
    let mut facts = Vec::new();
    for (links, read) in found {
        let linked = if links.is_empty() {
            None
        } else {
            Some(Arc::new(relinked(model, &links)?))
        };
        let mut own: Vec<_> = names
            .iter()
            .filter(|name| read.contains(*name) || (links.is_empty() && !q.facts.is_empty()))
            .collect();
        if own.is_empty() {
            own.push(&names[0]);
        }
        facts.extend(own.into_iter().map(|name| Fact {
            name: name.clone(),
            links: links.clone(),
            model: linked.clone(),
        }));
    }
    if facts.len() > MAX_FACTS {
        return Err(refused(
            "This visual combines too many tables and relationships.",
        ));
    }
    Ok(facts)
}

pub(super) fn plan(model: &SemanticModel, mut q: QuerySpec) -> ServiceResult<Plan> {
    q.sort_by_outputs();
    q.check_sort_names(model)?;
    let base = q.from_datasource.clone();
    if q.facts.iter().any(|fact| model.entity(fact).is_none()) {
        return Err(unsupported());
    }
    for parameter in &model.parameters {
        q.parameters
            .entry(parameter.name.clone())
            .or_insert_with(|| parameter.default_value.clone());
    }
    let alone = model
        .entities
        .iter()
        .map(|entity| entity.name.clone())
        .filter(|name| {
            !q.facts.contains(name)
                && !model
                    .relationships
                    .iter()
                    .any(|r| r.active && (r.from_entity == *name || r.to_entity == *name))
        })
        .collect();
    let mut splitter = Splitter {
        model,
        query: &q,
        facts: Vec::new(),
        links: Vec::new(),
        reach: Vec::new(),
        alone,
        columns: Vec::new(),
        budget: MAX_NODES,
    };
    splitter.facts = if switches_links(model, &q) {
        linked_facts(&mut splitter, &base)?
    } else {
        q.facts
            .iter()
            .map(|name| Fact {
                name: name.clone(),
                links: Vec::new(),
                model: None,
            })
            .collect()
    };
    splitter.reach = splitter
        .facts
        .iter()
        .map(|fact| {
            let model = fact.model.as_deref().unwrap_or(model);
            Reach {
                lookups: reached(model, &fact.name, true, false),
                filters: reached(model, &fact.name, false, false),
            }
        })
        .collect();
    let unreached = |entity: &str, fact: &str| {
        refused(&format!(
            "grouping by a field of '{entity}' needs one active many-to-one path from '{fact}'"
        ))
    };
    let mut bridged = vec![BTreeSet::new(); splitter.facts.len()];
    let mut foreign = vec![BTreeSet::new(); splitter.facts.len()];
    for key in &q.group_by {
        let read = splitter.reads(key, &base)?;
        for (index, (fact, reach)) in splitter.facts.iter().zip(&splitter.reach).enumerate() {
            let model = fact.model.as_deref().unwrap_or(model);
            let fact = &fact.name;
            let missing = read.difference(&reach.lookups);
            for entity in missing.filter(|entity| !splitter.alone.contains(*entity)) {
                let is_column = key.kind == "field_ref"
                    && model
                        .field(entity, &key.name)
                        .is_some_and(|field| field.expression.is_none());
                let known = if is_column && model.is_bridged(fact, entity) {
                    &mut bridged
                } else if is_column && !reach.filters.contains(entity) {
                    &mut foreign
                } else {
                    return Err(unreached(entity, fact));
                };
                known[index].insert(entity.clone());
            }
        }
    }
    let missing = splitter
        .facts
        .iter()
        .zip(&foreign)
        .find_map(|(fact, tables)| Some((fact.name.clone(), tables.first()?)));
    if let Some((fact, entity)) = missing {
        let mut limited = false;
        for p in q.filters.iter().filter(|p| p.op == "is_not_null") {
            if !matches!(p.expression.kind.as_str(), "measure_ref" | "agg") {
                continue;
            }
            let read = splitter.reads(&p.expression, &base)?;
            let resolved = resolve(
                &p.expression,
                &base,
                model,
                &q.parameters,
                &mut splitter.budget,
                (1, false),
            )?;
            limited |= !changes_filters(&resolved)
                && splitter.home(&read).is_some_and(|index| {
                    read.contains(&splitter.facts[index].name) && foreign[index].is_empty()
                });
        }
        if !limited {
            return Err(unreached(entity, &fact));
        }
    }
    let key_of = |e: &Expression| q.group_by.iter().position(|key| same(key, e, &base));
    let mut select = Vec::new();
    let mut measures = Vec::new();
    for item in &q.select {
        let expression = match key_of(&item.expression) {
            Some(index) => group(index),
            None => {
                let split = splitter.split(&item.expression, &base, &mut Vec::new(), 1)?;
                if !item.name().starts_with("__sort_") {
                    measures.push(split.clone());
                }
                split
            }
        };
        select.push(SelectItem {
            expression,
            alias: item.name().to_owned(),
        });
    }
    if q.selections
        .iter()
        .any(|p| p.expression.kind == "measure_ref")
    {
        return Err(unsupported());
    }
    let mut having = Vec::new();
    let mut rows = Vec::new();
    for p in q.filters.iter().chain(&q.selections) {
        let ranks = p.expression.kind == "modify" && p.expression.name == "rank_desc";
        if !ranks && !matches!(p.expression.kind.as_str(), "measure_ref" | "agg") {
            rows.push((p, splitter.reads(&p.expression, &base)?));
            continue;
        }
        let expression = if ranks {
            let [key, metric] = p.expression.children.as_slice() else {
                return Err(unsupported());
            };
            let index = key_of(key).ok_or_else(unsupported)?;
            if q.group_by.len() != 1 {
                return Err(refused(
                    "A ranking filter over several fact tables needs a single grouping field.",
                ));
            }
            let mut ranking = p.expression.clone();
            let metric = splitter.split(metric, &base, &mut Vec::new(), 1)?;
            ranking.children = vec![group(index), metric];
            ranking
        } else {
            splitter.split(&p.expression, &base, &mut Vec::new(), 1)?
        };
        having.push(Predicate {
            expression,
            ..p.clone()
        });
    }
    if !q.group_by.is_empty() {
        having.extend(present(&measures));
    }
    let columns = std::mem::take(&mut splitter.columns);
    let mut owners = vec![base.clone()];
    let mut parts = Vec::new();
    let facts: Vec<_> = splitter
        .facts
        .iter()
        .map(|fact| (fact.name.clone(), fact.model.clone()))
        .collect();
    for (fact, (name, linked)) in facts.iter().enumerate() {
        let model = linked.as_deref().unwrap_or(model);
        let own: Vec<usize> = (0..columns.len())
            .filter(|index| columns[*index].fact == fact)
            .collect();
        if own.is_empty() {
            continue;
        }
        let mut read = BTreeSet::new();
        for index in &own {
            splitter.collect(&columns[*index].expression, name, &mut read, 1)?;
        }
        for key in &q.group_by {
            splitter.collect(key, &base, &mut read, 1)?;
        }
        let mut filters = Vec::new();
        for (p, over) in &rows {
            let tied: BTreeSet<_> = over.difference(&splitter.alone).cloned().collect();
            let reach = &splitter.reach[fact];
            let applies = if tied.is_empty() {
                over.is_subset(&read)
            } else if tied.len() == over.len() && tied.is_subset(&reach.filters) {
                true
            } else if tied.is_disjoint(&reach.filters) {
                false
            } else {
                return Err(splitter.partly(over, fact));
            };
            if applies {
                filters.push(Predicate {
                    expression: splitter.qualified(&p.expression, &base, fact)?,
                    ..(*p).clone()
                });
            }
        }
        let mut group_by = Vec::new();
        for key in &q.group_by {
            group_by.push(splitter.qualified(key, &base, fact)?);
        }
        let select = group_by
            .iter()
            .enumerate()
            .map(|(index, key)| (key.clone(), format!("__group_{index}")))
            .chain(own.iter().map(|index| {
                (
                    columns[*index].expression.clone(),
                    format!("__part_{index}"),
                )
            }))
            .map(|(expression, alias)| SelectItem { expression, alias })
            .collect();
        let mut plan = super::plan_across(
            model,
            QuerySpec {
                from_datasource: name.clone(),
                select,
                filters,
                group_by,
                parameters: q.parameters.clone(),
                ..Default::default()
            },
            &bridged[fact],
            &foreign[fact],
            false,
        )?;
        let mut selected = plan.query.select.iter();
        if !bridged[fact].is_empty() && selected.any(|item| changes_filters(&item.expression)) {
            return Err(refused(&format!(
                "A measure of '{name}' that changes filters cannot be grouped exactly across a shared table."
            )));
        }
        plan.context = true;
        plan.views = plan
            .owners
            .iter()
            .map(|owner| {
                owners
                    .iter()
                    .position(|known| known == owner)
                    .unwrap_or_else(|| {
                        owners.push(owner.clone());
                        owners.len() - 1
                    })
            })
            .collect();
        parts.push(Part {
            plan,
            model: linked.clone(),
            foreign: !foreign[fact].is_empty(),
            columns: own,
        });
    }
    if parts.is_empty() {
        return Err(refused(
            "A query over several fact tables needs at least one measure.",
        ));
    }
    if owners.len() > 33 {
        return Err(unsupported());
    }
    let keys: Vec<_> = (0..q.group_by.len()).map(group).collect();
    let inputs: Vec<_> = (0..columns.len())
        .map(|index| Expression::field(&format!("__part_{index}")))
        .collect();
    let aliases = keys
        .iter()
        .chain(&inputs)
        .map(|column| ((base.clone(), column.name.clone()), column.name.clone()))
        .collect();
    let counted = (0..columns.len())
        .filter(|index| !keys.is_empty() && columns[*index].counts)
        .collect();
    Ok(Plan {
        views: (0..owners.len()).collect(),
        owners,
        steps: Vec::new(),
        detached: BTreeSet::new(),
        having,
        context: true,
        aliases,
        blends: Vec::new(),
        parts,
        counted,
        along: None,
        query: QuerySpec {
            select,
            filters: Vec::new(),
            selections: Vec::new(),
            group_by: keys.into_iter().chain(inputs).collect(),
            facts: Vec::new(),
            omit_blank_rows: false,
            ..q.clone()
        },
    })
}

fn merged_field(name: &str, physical_type: PhysicalType) -> PhysicalField {
    PhysicalField {
        name: name.into(),
        nullable: true,
        physical_type,
        precision: None,
        scale: None,
        time_unit: None,
        timezone: None,
    }
}

type Statement = (String, Vec<String>, Vec<(String, &'static str)>);

pub(crate) fn compile(
    plan: &mut Plan,
    model: &SemanticModel,
    manifests: &[DatasetManifest],
    access: &Access<'_>,
    b: &mut Bindings,
) -> ServiceResult<Statement> {
    let groups = plan
        .query
        .group_by
        .iter()
        .filter(|key| key.name.starts_with("__group_"))
        .count();
    let listed = |prefix: &str| -> String {
        (0..groups)
            .map(|index| format!("{prefix}k{index}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let mut fields = BTreeMap::new();
    let mut checks: Vec<(String, &'static str)> = Vec::new();
    let mut ctes = Vec::new();
    let mut evaluated = Vec::new();
    let mut unions = Vec::new();
    let mut disconnected = false;
    let mut columns: Vec<String> = (0..groups)
        .map(|index| format!("m.k{index} AS \"__group_{index}\""))
        .collect();
    let mut joins = String::new();
    for (index, part) in plan.parts.iter_mut().enumerate() {
        let model = part.model.as_deref().unwrap_or(model);
        let own: Vec<_> = part
            .plan
            .views
            .iter()
            .map(|view| manifests.get(*view).cloned().ok_or_else(invalid))
            .collect::<ServiceResult<_>>()?;
        let mut read = super::source(&mut part.plan, model, &own, access, b)?;
        for check in read.checks {
            if !checks.contains(&check) {
                checks.push(check);
            }
        }
        ctes.push(format!(
            "rows_{index} AS (WITH {} SELECT * FROM __secured)",
            read.ctes.join(",")
        ));
        read.ctes.pop();
        let rows = format!("__secured AS (SELECT * FROM rows_{index})");
        read.ctes.push(rows.clone());
        let names = output(&part.plan.query)?;
        let mut sql = Sql {
            fields: &read.fields,
            params: &mut *b,
            query: &part.plan.query,
        };
        for (item, name) in part.plan.query.select.iter().zip(&names) {
            let kind = sql.kind(&item.expression).unwrap_or(PhysicalType::Float64);
            fields.insert(name.clone(), merged_field(name, kind));
        }
        let at = read.ctes.len();
        let statement =
            crate::context::compile(&part.plan, model, &mut sql, &mut read.ctes, &names)?;
        if groups > 0 {
            let driving = std::mem::replace(
                &mut read.ctes[at],
                format!(
                    "__groups AS (SELECT {},__snapshot_row FROM __merged)",
                    listed("")
                ),
            );
            if !part.foreign {
                disconnected |= part.plan.query.group_by.iter().any(|key| {
                    key.fields().iter().any(|field| {
                        part.plan
                            .owner(field)
                            .is_some_and(|i| part.plan.detached.contains(&i))
                    })
                });
                let read = if part.plan.detached.is_empty() {
                    rows
                } else {
                    read.ctes[..at].join(",")
                };
                ctes.push(format!(
                    "groups_{index} AS (WITH {read},{driving} SELECT {} FROM __groups)",
                    listed("")
                ));
                unions.push(format!("SELECT {} FROM groups_{index}", listed("")));
            }
        }
        evaluated.push(format!(
            "part_{index} AS (WITH {} {statement})",
            read.ctes.join(",")
        ));
        for column in &part.columns {
            let name = format!("p{index}.\"__part_{column}\"");
            columns.push(if plan.counted.contains(column) {
                format!("nullif({name},0) AS \"__part_{column}\"")
            } else {
                name
            });
        }
        if groups > 0 {
            let on = (0..groups)
                .map(|key| format!("p{index}.\"__group_{key}\" IS NOT DISTINCT FROM m.k{key}"))
                .collect::<Vec<_>>()
                .join(" AND ");
            joins += &format!(" JOIN part_{index} p{index} ON {on}");
        } else {
            joins += &format!(" CROSS JOIN part_{index} p{index}");
        }
    }
    let merged = if groups > 0 {
        let keys = listed("");
        let union = unions.join(" UNION ");
        let source = if disconnected && unions.len() > 1 {
            use crate::context::{MAX_COMBINATIONS, TOO_MANY_COMBINATIONS};
            ctes.push(format!("__combined AS MATERIALIZED ({union})"));
            format!(
                "__combined WHERE (SELECT CASE WHEN count(*)>{MAX_COMBINATIONS} THEN error('{TOO_MANY_COMBINATIONS}') ELSE TRUE END FROM __combined)"
            )
        } else {
            format!("({union})")
        };
        format!(
            "__merged AS (SELECT {keys},row_number() OVER (ORDER BY {keys}) AS __snapshot_row FROM {source})"
        )
    } else {
        "__merged AS (SELECT 0 AS __snapshot_row)".into()
    };
    ctes.push(merged);
    ctes.append(&mut evaluated);
    ctes.push(format!(
        "__secured AS (SELECT {},m.__snapshot_row FROM __merged m{joins})",
        columns.join(",")
    ));
    let names = output(&plan.query)?;
    let mut sql = Sql {
        fields: &fields,
        params: b,
        query: &plan.query,
    };
    let statement = crate::context::compile(plan, model, &mut sql, &mut ctes, &names)?;
    let statement = format!("WITH {} {statement}", ctes.join(","));
    crate::sql::bounded(&statement)?;
    Ok((statement, names, checks))
}
