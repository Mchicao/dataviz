use crate::{
    errors::*,
    model::*,
    relationships::Plan,
    sql::{Sql, ident, selection},
};
use dataviz_dataset_snapshot::PhysicalType;
use dataviz_service_core::ServiceResult;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Default)]
struct Context {
    terms: Vec<(BTreeSet<String>, String)>,
}
impl Context {
    fn kept(
        &self,
        plan: &Plan,
        domain: Option<usize>,
    ) -> ServiceResult<Vec<&(BTreeSet<String>, String)>> {
        let mut kept = Vec::new();
        for term in &self.terms {
            let count = term
                .0
                .iter()
                .filter(|f| {
                    plan.owner(f)
                        .is_some_and(|i| domain.map_or(!plan.detached.contains(&i), |d| d == i))
                })
                .count();
            if count > 0 && count != term.0.len() {
                return Err(unsupported());
            }
            if count > 0 || term.0.is_empty() {
                kept.push(term);
            }
        }
        Ok(kept)
    }
    fn conditions(&self, plan: &Plan, domain: Option<usize>) -> ServiceResult<String> {
        let parts: Vec<_> = self
            .kept(plan, domain)?
            .iter()
            .map(|(_, sql)| format!("({sql})"))
            .collect();
        Ok(if parts.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", parts.join(" AND "))
        })
    }
    fn without(&self, target: &BTreeSet<String>) -> ServiceResult<Self> {
        let mut next = Self::default();
        for (f, s) in &self.terms {
            if f.is_disjoint(target) {
                next.terms.push((f.clone(), s.clone()))
            } else if !f.is_subset(target) {
                return Err(unsupported());
            }
        }
        Ok(next)
    }
}
struct Frame {
    alias: usize,
    parent: Option<usize>,
    ctx: Context,
    keys: Vec<String>,
}
struct Rows {
    sql: String,
    keys: Vec<String>,
    given: bool,
    table: Option<String>,
}
struct Sorted {
    key: String,
    other: Option<String>,
    raw: String,
    direction: &'static str,
}
struct Gathered {
    id: usize,
    aggregate: String,
    zero: bool,
}
struct Batch {
    level: usize,
    keys: Vec<usize>,
    on: String,
    local: String,
    members: Vec<Gathered>,
}
struct Compiler<'a, 'b, 'c> {
    plan: &'a Plan,
    model: &'a SemanticModel,
    sql: &'b mut Sql<'c>,
    filtered: Context,
    current: Context,
    keys: Vec<(String, String)>,
    rendered: HashMap<(String, bool, Vec<String>, String), String>,
    layers: Vec<Vec<String>>,
    levels: Vec<usize>,
    frames: Vec<Frame>,
    frame: Option<usize>,
    serial: usize,
    batches: Vec<Batch>,
}
const LONG_VALUE: usize = 256;
pub(crate) const MAX_COMBINATIONS: usize = 100_000;
pub(crate) const INVALID_PERIOD: &str = "Shifted periods require contiguous dates";
pub(crate) const TOO_MANY_COMBINATIONS: &str =
    "Tables without relationships give more than 100000 combinations of groups.";

pub(crate) fn steady(value: &str) -> String {
    format!("CAST(format('{{:.14e}}',CAST(({value}) AS DOUBLE)) AS DOUBLE)")
}
fn listed(columns: &[String]) -> String {
    columns.join(",")
}

fn table_fields(
    plan: &Plan,
    model: &SemanticModel,
    entity: &str,
) -> ServiceResult<BTreeSet<String>> {
    let Some(owner) = plan.owners.iter().position(|name| name == entity) else {
        model.entity(entity).ok_or_else(unsupported)?;
        return Ok(BTreeSet::new());
    };
    if owner != 0 && plan.steps.iter().any(|step| step.parent == owner) {
        return Err(unsupported());
    }
    Ok(plan
        .aliases
        .values()
        .filter(|alias| {
            plan.owner(alias)
                .is_some_and(|i| i == owner || (owner == 0 && !plan.detached.contains(&i)))
        })
        .cloned()
        .collect())
}
fn has_active_link(model: &SemanticModel, name: &str) -> bool {
    model
        .relationships
        .iter()
        .any(|r| r.active && (r.from_entity == name || r.to_entity == name))
}
fn row_fields(e: &Expression, found: &mut BTreeSet<String>) {
    match e.kind.as_str() {
        "modify" if e.name == "among_values" && !e.children.is_empty() => {
            row_fields(&e.children[0], found);
        }
        "agg" | "modify" => (),
        "field_ref" => {
            found.insert(e.name.clone());
        }
        _ => {
            for child in &e.children {
                row_fields(child, found);
            }
        }
    }
}
impl Compiler<'_, '_, '_> {
    fn level(&self, sql: &str) -> usize {
        sql.split("g.v")
            .skip(1)
            .filter_map(|rest| {
                let digits =
                    rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
                self.levels.get(rest[..digits].parse::<usize>().ok()?)
            })
            .max()
            .map_or(0, |level| level + 1)
    }
    fn place(&mut self, level: usize) -> usize {
        if self.layers.len() == level {
            self.layers.push(Vec::new());
        }
        let id = self.levels.len();
        self.levels.push(level);
        id
    }
    fn reads_frame(&self, sql: &str) -> bool {
        self.frames
            .iter()
            .any(|frame| sql.contains(&format!("r{}.", frame.alias)))
    }
    fn batching(&self) -> bool {
        #[cfg(test)]
        {
            !self.plan.query.force_correlated
        }
        #[cfg(not(test))]
        {
            true
        }
    }
    fn lift(&mut self, sql: String) -> String {
        if self.reads_frame(&sql) {
            return sql;
        }
        let id = self.place(self.level(&sql));
        self.layers[self.levels[id]].push(format!("{sql} AS v{id}"));
        format!("g.v{id}")
    }
    fn gather(
        &mut self,
        e: &Expression,
        aggregate: &str,
        text: &str,
        ctx: &Context,
    ) -> ServiceResult<Option<String>> {
        let lower = text.to_ascii_lowercase();
        let bare = |name: &str| lower.contains(&format!("\"{name}\""));
        if aggregate.contains("g.")
            || self.reads_frame(text)
            || text.contains("__snapshot_row")
            || (0..self.keys.len()).any(|i| bare(&format!("k{i}")))
            || (0..self.levels.len()).any(|id| bare(&format!("v{id}")))
        {
            return Ok(None);
        }
        let mut on = Vec::new();
        let mut local = Vec::new();
        let mut keys = Vec::new();
        for (_, term) in ctx.kept(self.plan, None)? {
            let key = self.keys.iter().position(|(sql, _)| sql == term);
            if key.is_some() || term.contains("g.") {
                if term.contains("SELECT ") {
                    return Ok(None);
                }
                keys.extend(key);
                on.push(format!("({term})"));
            } else {
                local.push(format!("({term})"));
            }
        }
        if on.is_empty() {
            return Ok(None);
        }
        if keys.len() != on.len() {
            keys.clear();
        }
        let on = on.join(" AND ");
        let local = if local.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", local.join(" AND "))
        };
        let level = self.level(text);
        let id = self.place(level);
        let member = Gathered {
            id,
            aggregate: aggregate.to_owned(),
            zero: matches!(e.name.as_str(), "count" | "count_distinct"),
        };
        if let Some(batch) = self
            .batches
            .iter_mut()
            .find(|b| b.level == level && b.on == on && b.local == local)
        {
            batch.members.push(member);
        } else {
            self.batches.push(Batch {
                level,
                keys,
                on,
                local,
                members: vec![member],
            });
        }
        Ok(Some(format!("g.v{id}")))
    }
    fn level_ctes(&self, level: usize, groups: &str, ctes: &mut Vec<String>) -> String {
        if !self.batches.iter().any(|b| b.level == level) {
            ctes.push(format!(
                "__values{level} AS (SELECT g.*,{} FROM {groups} g)",
                self.layers[level].join(",")
            ));
            return format!("__values{level}");
        }
        let base = format!("__b{level}_g");
        ctes.push(format!("{base} AS MATERIALIZED (SELECT * FROM {groups})"));
        let mut columns = vec!["g.*".to_owned()];
        let mut joins = Vec::new();
        let shown = |value: String, zero: bool| {
            if zero {
                format!("coalesce({value},0)")
            } else {
                value
            }
        };
        for (batch, found) in self.batches.iter().enumerate() {
            if found.level != level {
                continue;
            }
            let name = format!("__a{level}_{batch}");
            let alias = format!("a{batch}");
            let mut group = Vec::new();
            let mut on = Vec::new();
            for key in &found.keys {
                group.push(format!("({}) AS k{key}", self.keys[*key].1));
                on.push(format!("{alias}.k{key} IS NOT DISTINCT FROM g.k{key}"));
            }
            let source = if found.keys.is_empty() {
                group.push("g.__snapshot_row AS __gid".into());
                on.push(format!("{alias}.__gid = g.__snapshot_row"));
                format!("__secured JOIN {base} g ON {}", found.on)
            } else {
                "__secured".into()
            };
            let ordinals = (1..=group.len())
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(",");
            for member in &found.members {
                let id = member.id;
                group.push(format!("{} AS v{id}", member.aggregate));
                columns.push(format!(
                    "{} AS v{id}",
                    shown(format!("{alias}.v{id}"), member.zero)
                ));
            }
            ctes.push(format!(
                "{name} AS (SELECT {} FROM {source}{} GROUP BY {ordinals})",
                group.join(","),
                found.local
            ));
            joins.push(format!("LEFT JOIN {name} {alias} ON {}", on.join(" AND ")));
        }
        columns.extend(self.layers[level].iter().cloned());
        ctes.push(format!(
            "__values{level} AS (SELECT {} FROM {base} g {})",
            columns.join(","),
            joins.join(" ")
        ));
        format!("__values{level}")
    }
    fn once(
        &mut self,
        e: &Expression,
        ctx: &Context,
        by_row: bool,
        build: impl FnOnce(&mut Self) -> ServiceResult<String>,
    ) -> ServiceResult<String> {
        let text = format!("{e:?}");
        let framed = ["\"outer_context\"", "\"row_value\""]
            .iter()
            .any(|name| text.contains(name));
        let scope = match self.frame {
            _ if framed => {
                let open: Vec<_> = self.frames.iter().map(|frame| frame.alias).collect();
                format!("{open:?}{:?}", self.frame)
            }
            Some(_) => "inner".to_owned(),
            None => String::new(),
        };
        let terms = ctx.terms.iter().map(|(_, sql)| sql.clone()).collect();
        let key = (text, by_row, terms, scope);
        if let Some(sql) = self.rendered.get(&key) {
            return Ok(sql.clone());
        }
        let sql = build(self)?;
        self.rendered.insert(key, sql.clone());
        Ok(sql)
    }
    fn render(&mut self, e: &Expression, ctx: &Context) -> ServiceResult<String> {
        self.once(e, ctx, false, |this| {
            let sql = this.compute(e, ctx)?;
            let long = e.kind != "modify"
                && sql.len() > LONG_VALUE
                && sql.contains("g.v")
                && !sql.contains("error(");
            Ok(if sql.starts_with("(SELECT ") || long {
                this.lift(sql)
            } else {
                sql
            })
        })
    }
    fn row(&mut self, e: &Expression, ctx: &Context) -> ServiceResult<String> {
        self.once(e, ctx, true, |this| this.compute_row(e, ctx))
    }
    fn compute_row(&mut self, e: &Expression, ctx: &Context) -> ServiceResult<String> {
        match e.kind.as_str() {
            "modify" if e.name == "among_values" => self.among(e, ctx),
            "agg" | "modify" => self.render(e, ctx),
            "field_ref" => self.sql.expr(e),
            _ => {
                if let Some(lists) = self.sql.relabel_lists(e)? {
                    let x = self.row(&e.children[0], ctx)?;
                    return Ok(crate::sql::relabeled(&x, &lists));
                }
                let args = crate::sql::arguments(e, |child| self.row(child, ctx))?;
                self.sql.combine(e, &args)
            }
        }
    }
    fn among(&mut self, e: &Expression, ctx: &Context) -> ServiceResult<String> {
        let [column, table] = e.children.as_slice() else {
            return Err(unsupported());
        };
        let rows = self.rows(table, ctx)?;
        if column.kind != "field_ref" || rows.keys.len() != 1 {
            return Err(unsupported());
        }
        let folded = |x: &str| match e.op.as_str() {
            "folded" => format!("lower({x})"),
            _ => x.to_owned(),
        };
        let listed = folded("x0");
        let found = self.lift(format!("(SELECT list({listed}) FROM ({}))", rows.sql));
        let x = folded(&self.sql.expr(column)?);
        Ok(format!(
            "coalesce(CASE WHEN {x} IS NULL THEN len({found})>list_count({found}) ELSE list_contains({found},{x}) END,FALSE)"
        ))
    }
    fn cleared(&self, ctx: &Context, entity: &str) -> ServiceResult<Context> {
        if entity.is_empty() {
            return Ok(Context::default());
        }
        ctx.without(&table_fields(self.plan, self.model, entity)?)
    }
    fn aside(&self, shape: &str, ctx: &Context, next: Context) -> ServiceResult<Context> {
        let removed = |sql: &String| {
            !next.terms.iter().any(|(_, kept)| kept == sql)
                && !self.current.terms.iter().any(|(_, given)| given == sql)
        };
        match shape {
            "" => Ok(next),
            "aside" if !ctx.terms.iter().any(|(_, sql)| removed(sql)) => Ok(next),
            _ => Err(unsupported()),
        }
    }
    fn selected(&self, ctx: &Context, target: &BTreeSet<String>) -> ServiceResult<Context> {
        if self.frame.is_some() {
            return Err(unsupported());
        }
        self.filtered.without(target)?;
        let mut next = ctx.without(target)?;
        next.terms.extend(
            self.filtered
                .terms
                .iter()
                .filter(|(fields, _)| !fields.is_disjoint(target))
                .cloned(),
        );
        Ok(next)
    }
    fn outside<T>(
        &mut self,
        build: impl FnOnce(&mut Self, &Context) -> ServiceResult<T>,
    ) -> ServiceResult<T> {
        let index = self.frame.ok_or_else(unsupported)?;
        let ctx = self.frames[index].ctx.clone();
        self.frame = self.frames[index].parent;
        let result = build(self, &ctx);
        self.frame = Some(index);
        result
    }
    fn each<T>(
        &mut self,
        rows: &Rows,
        ctx: &Context,
        build: impl FnOnce(&mut Self, &Context) -> ServiceResult<T>,
    ) -> ServiceResult<(usize, T)> {
        let ctx = &match &rows.table {
            Some(entity) => ctx.without(&table_fields(self.plan, self.model, entity)?)?,
            None => ctx.clone(),
        };
        let mut next = match ctx.without(&rows.keys.iter().cloned().collect()) {
            Err(_) if rows.given => ctx.clone(),
            cleared => cleared?,
        };
        let alias = self.serial;
        self.serial += 1;
        for (index, key) in rows.keys.iter().enumerate() {
            next.terms.push((
                BTreeSet::from([key.clone()]),
                format!("{} IS NOT DISTINCT FROM r{alias}.x{index}", ident(key)?),
            ));
        }
        let parent = self.frame;
        self.frames.push(Frame {
            alias,
            parent,
            ctx: ctx.clone(),
            keys: rows.keys.clone(),
        });
        self.frame = Some(self.frames.len() - 1);
        let result = build(self, &next);
        self.frames.pop();
        self.frame = parent;
        Ok((alias, result?))
    }
    fn rows(&mut self, table: &Expression, ctx: &Context) -> ServiceResult<Rows> {
        if table.kind == "field_ref" {
            return self.domain(std::slice::from_ref(table), "", false, ctx);
        }
        if table.kind != "modify" {
            return Err(unsupported());
        }
        let plan = self.plan;
        match (table.name.as_str(), table.children.as_slice()) {
            ("outer_context", [inner]) => self.outside(|this, ctx| this.rows(inner, ctx)),
            ("table_values", fields) if !fields.is_empty() => {
                let base = plan.owners[0].as_str();
                let shape = match (table.entity.as_str(), table.op.as_str(), table.distinct) {
                    ("", "", true) => "distinct",
                    ("", shape @ ("" | "all" | "selected"), false) => shape,
                    ("", "all", true) => "all_distinct",
                    (entity, shape @ ("every" | "every_all" | "every_selected"), false)
                        if plan.owners.iter().any(|owner| owner == entity) =>
                    {
                        return self.domain(fields, shape, entity == base, ctx);
                    }
                    (entity, shape @ ("" | "all" | "selected"), _) if entity == base => {
                        return self.domain(fields, shape, true, ctx);
                    }
                    (entity, "", _) if !entity.is_empty() => {
                        let owned = |field: &Expression| {
                            let owner = plan.owner(&field.name);
                            owner.is_some_and(|owner| plan.owners[owner] == entity)
                        };
                        if !fields.iter().all(owned) {
                            return Err(unsupported());
                        }
                        "distinct"
                    }
                    _ => return Err(unsupported()),
                };
                self.domain(fields, shape, false, ctx)
            }
            ("table_rows", [key]) => {
                let shape = match table.op.as_str() {
                    "" => "distinct",
                    shape @ ("all" | "selected") => shape,
                    _ => return Err(unsupported()),
                };
                let rows = self.domain(std::slice::from_ref(key), shape, false, ctx)?;
                Ok(Rows {
                    table: Some(table.entity.clone()),
                    ..rows
                })
            }
            ("filter_values", [inner, test]) => {
                let rows = self.rows(inner, ctx)?;
                let (alias, test) = self.each(&rows, ctx, |this, next| this.render(test, next))?;
                Ok(Rows {
                    sql: format!(
                        "SELECT r{alias}.* FROM ({}) r{alias} WHERE {test}",
                        rows.sql
                    ),
                    ..rows
                })
            }
            ("top_values", [inner, count, orders @ ..]) if !orders.is_empty() => {
                let count = self.render(count, ctx)?;
                let rows = self.rows(inner, ctx)?;
                let (alias, orders) = self.each(&rows, ctx, |this, next| {
                    orders
                        .iter()
                        .map(|order| this.sorted(order, next))
                        .collect::<ServiceResult<Vec<_>>>()
                })?;
                if orders.iter().any(|order| order.other.is_some()) {
                    return Err(unsupported());
                }
                let mut columns = vec![format!("r{alias}.*")];
                let mut sorts = Vec::new();
                let mut peers = Vec::new();
                for (index, order) in orders.iter().enumerate() {
                    columns.push(format!(
                        "{} AS o{index},{} AS p{index}",
                        order.key, order.raw
                    ));
                    sorts.push(format!("o{index}{}", order.direction));
                    peers.push(format!("o{index}"));
                }
                let rank = format!("rank() OVER (ORDER BY {})", listed(&sorts));
                let peers = format!("OVER (PARTITION BY {})", listed(&peers));
                let mixed: Vec<_> = (0..orders.len())
                    .map(|index| {
                        format!("count(p{index}) {peers} BETWEEN 1 AND count(*) {peers}-1")
                    })
                    .collect();
                let names: Vec<_> = (0..rows.keys.len())
                    .map(|index| format!("x{index}"))
                    .collect();
                Ok(Rows {
                    sql: format!(
                        "SELECT {} FROM (SELECT {} FROM ({}) r{alias}) QUALIFY CASE WHEN {rank}>coalesce({count},0) THEN FALSE WHEN {rank}+count(*) {peers}-1>coalesce({count},0) AND ({}) THEN error('Tied rows mix blanks and zeros') ELSE TRUE END",
                        listed(&names),
                        listed(&columns),
                        rows.sql,
                        mixed.join(" OR ")
                    ),
                    ..rows
                })
            }
            _ => Err(unsupported()),
        }
    }
    fn domain(
        &mut self,
        fields: &[Expression],
        shape: &str,
        base: bool,
        ctx: &Context,
    ) -> ServiceResult<Rows> {
        let plan = self.plan;
        if fields.iter().any(|field| field.kind != "field_ref") {
            return Err(unsupported());
        }
        let keys: Vec<_> = fields.iter().map(|field| field.name.clone()).collect();
        let given = match shape {
            "all" | "all_distinct" | "every_all" => Context::default(),
            "selected" | "every_selected" if self.frame.is_some() => return Err(unsupported()),
            "selected" | "every_selected" => self.filtered.clone(),
            _ => ctx.clone(),
        };
        let owners = keys
            .iter()
            .map(|key| plan.owner(key).ok_or_else(unsupported))
            .collect::<ServiceResult<BTreeSet<_>>>()?;
        let joined = |owner: &usize| !plan.detached.contains(owner) && !plan.standalone(*owner);
        let within = |owner: &usize| !plan.detached.contains(owner);
        let whole = shape == "every_all" && owners.len() == 1 && !base;
        let domain = if whole {
            owners.first().copied()
        } else if owners.iter().all(joined) || (base && owners.iter().all(within)) {
            None
        } else if owners.len() == 1 && !base {
            owners.first().copied()
        } else {
            return Err(unsupported());
        };
        let mut columns = Vec::new();
        let mut missing = Vec::new();
        for (index, key) in keys.iter().enumerate() {
            let column = ident(key)?;
            columns.push(format!("{column} AS x{index}"));
            missing.push(format!("{column} IS NULL"));
        }
        let columns = listed(&columns);
        let conditions = given.conditions(plan, domain)?;
        let sql = match domain {
            None if shape.starts_with("every") && base => {
                format!("SELECT {columns} FROM __secured{conditions}")
            }
            None if shape.starts_with("every") => return Err(unsupported()),
            Some(owner) if shape.starts_with("every") => {
                format!("SELECT {columns} FROM dimension_{owner}{conditions}")
            }
            None => format!("SELECT DISTINCT {columns} FROM __secured{conditions}"),
            Some(owner)
                if plan.detached.contains(&owner)
                    || matches!(shape, "distinct" | "all_distinct") =>
            {
                format!("SELECT DISTINCT {columns} FROM dimension_{owner}{conditions}")
            }
            Some(owner) => {
                let link = if conditions.is_empty() {
                    " WHERE "
                } else {
                    " AND "
                };
                format!(
                    "SELECT {columns} FROM dimension_{owner}{conditions} UNION SELECT {columns} FROM __secured{conditions}{link}{}",
                    missing.join(" AND ")
                )
            }
        };
        Ok(Rows {
            sql,
            keys,
            table: None,
            given: matches!(shape, "" | "distinct" | "every"),
        })
    }
    fn compared(&mut self, e: &Expression, ctx: &Context) -> ServiceResult<String> {
        let value = self.render(e, ctx)?;
        Ok(match self.sql.kind(e) {
            Some(PhysicalType::Float64) => steady(&value),
            Some(PhysicalType::Int64 | PhysicalType::Decimal) => value,
            _ => return Err(unsupported()),
        })
    }
    fn score(&mut self, e: &Expression, ctx: &Context) -> ServiceResult<String> {
        Ok(format!("coalesce({},0)", self.compared(e, ctx)?))
    }
    fn sorted(&mut self, order: &Expression, ctx: &Context) -> ServiceResult<Sorted> {
        let (value, direction) = match (order.name.as_str(), order.children.as_slice()) {
            ("descending", [value]) if order.kind == "modify" => (value, " DESC"),
            _ => (order, ""),
        };
        let raw = self.render(value, ctx)?;
        let mut other = None;
        let key = match self.sql.kind(value).ok_or_else(unsupported)? {
            PhysicalType::String => {
                let [key, alternative] = self.sql.collated(&format!("coalesce({raw},'')"))?;
                other = Some(alternative);
                key
            }
            PhysicalType::Boolean => format!("coalesce({raw},FALSE)"),
            PhysicalType::Date | PhysicalType::Timestamp => {
                format!("coalesce({raw},CAST('1899-12-30' AS DATE))")
            }
            _ => self.score(value, ctx)?,
        };
        Ok(Sorted {
            key,
            other,
            raw,
            direction,
        })
    }
    fn joined(
        &mut self,
        body: &Expression,
        table: &Expression,
        separator: &str,
        orders: &[Expression],
        ctx: &Context,
    ) -> ServiceResult<String> {
        let rows = self.rows(table, ctx)?;
        let (alias, (text, orders)) = self.each(&rows, ctx, |this, next| {
            let text = this.render(body, next)?;
            let orders = orders
                .iter()
                .map(|order| this.sorted(order, next))
                .collect::<ServiceResult<Vec<_>>>()?;
            Ok((text, orders))
        })?;
        let separator = separator.replace('\'', "''");
        let mut columns = vec![format!("coalesce({text},'') AS t")];
        let mut sorts = Vec::new();
        let mut others = Vec::new();
        let mut undefined = Vec::new();
        for (index, order) in orders.iter().enumerate() {
            columns.push(format!("{} AS o{index}", order.key));
            sorts.push(format!("o{index}{}", order.direction));
            if let Some(other) = &order.other {
                columns.push(format!("{other} AS u{index}"));
                others.push(format!("u{index}{}", order.direction));
                undefined.push(format!("count(o{index})<count(*)"));
            } else {
                others.push(format!("o{index}{}", order.direction));
            }
        }
        for index in 0..rows.keys.len() {
            columns.push(format!("r{alias}.x{index} AS s{index}"));
            sorts.push(format!("s{index}"));
            others.push(format!("s{index}"));
        }
        sorts.push("t".to_owned());
        others.push("t".to_owned());
        let combined =
            |sorts: &[String]| format!("string_agg(t,'{separator}' ORDER BY {})", listed(sorts));
        let whole = combined(&sorts);
        if others != sorts {
            undefined.push(format!("{whole} IS DISTINCT FROM {}", combined(&others)));
        }
        if undefined.is_empty() {
            undefined.push("FALSE".to_owned());
        }
        let packed = self.lift(format!(
            "(SELECT struct_pack(t:={whole},tied:={}) FROM (SELECT {} FROM ({}) r{alias}))",
            undefined.join(" OR "),
            listed(&columns),
            rows.sql
        ));
        Ok(format!(
            "list_extract(list_transform([{packed}],lambda v: CASE WHEN v.tied THEN error('Concatenated values have no defined order') ELSE v.t END),1)"
        ))
    }
    fn decided(&mut self, test: &Expression, ctx: &Context) -> ServiceResult<Option<bool>> {
        let shown = |name: &str| matches!(name, "in_scope" | "is_filtered" | "is_cross_filtered");
        Ok(
            match (test.kind.as_str(), test.name.as_str(), test.op.as_str()) {
                ("literal", ..) => test.value.as_bool(),
                ("modify", name, _)
                    if shown(name)
                        || (name == "outer_context"
                            && test.children.iter().all(|inner| shown(&inner.name))) =>
                {
                    match self.render(test, ctx)?.as_str() {
                        "TRUE" => Some(true),
                        "FALSE" => Some(false),
                        _ => None,
                    }
                }
                ("unary", _, "not") if test.children.len() == 1 => {
                    self.decided(&test.children[0], ctx)?.map(|passes| !passes)
                }
                ("binary", _, op @ ("and" | "or")) if test.children.len() == 2 => {
                    let ending = op == "or";
                    let left = self.decided(&test.children[0], ctx)?;
                    let right = self.decided(&test.children[1], ctx)?;
                    if left == Some(ending) || right == Some(ending) {
                        Some(ending)
                    } else if left.is_some() && right.is_some() {
                        Some(!ending)
                    } else {
                        None
                    }
                }
                _ => None,
            },
        )
    }
    fn period(
        &mut self,
        shape: &str,
        fields: &BTreeSet<String>,
        test: String,
        ctx: &Context,
    ) -> ServiceResult<String> {
        let plan = self.plan;
        let key = fields
            .first()
            .filter(|key| fields.len() == 1 && plan.calendar(self.model, key))
            .ok_or_else(unsupported)?;
        let whole = match shape {
            "calendar" => return Ok(test),
            "contiguous" => "",
            "shifted" => " AND (a=b OR (a<last_day(a) AND (b<last_day(b) OR day(a)=1)))",
            _ => return Err(unsupported()),
        };
        let owner = plan.owner(key).ok_or_else(unsupported)?;
        let day = format!("CAST({} AS DATE)", ident(key)?);
        let valid = self.lift(format!(
            "(SELECT coalesce(days=b-a+1{whole},TRUE) FROM (SELECT min({day}) AS a,max({day}) AS b,count(DISTINCT {day}) AS days FROM dimension_{owner}{}))",
            ctx.conditions(plan, Some(owner))?
        ));
        Ok(format!(
            "CASE WHEN {valid} THEN {test} ELSE error('{INVALID_PERIOD}') END"
        ))
    }
    fn compute(&mut self, e: &Expression, ctx: &Context) -> ServiceResult<String> {
        let plan = self.plan;
        let q = &plan.query;
        if let Some(i) = q.group_by.iter().position(|g| g == e) {
            return Ok(format!("g.k{i}"));
        }
        if e.kind == "agg" {
            let mut owners = e
                .fields()
                .iter()
                .map(|a| plan.owner(a).ok_or_else(unsupported))
                .collect::<ServiceResult<BTreeSet<_>>>()?;
            if owners.is_empty() && self.model.entity(&e.entity).is_some() {
                let owner = plan
                    .owners
                    .iter()
                    .position(|name| name == &e.entity)
                    .filter(|i| *i == 0 || plan.detached.contains(i) || plan.standalone(*i))
                    .ok_or_else(unsupported)?;
                owners.insert(owner);
            }
            let is_joined =
                owners.contains(&0) && owners.iter().all(|owner| !plan.detached.contains(owner));
            let domain = owners
                .iter()
                .find(|owner| {
                    !is_joined && (plan.detached.contains(owner) || plan.standalone(**owner))
                })
                .copied();
            let repeats = |owner: &usize| {
                let name = &plan.owners[*owner];
                plan.detached.contains(owner)
                    && !q.group_by.is_empty()
                    && has_active_link(self.model, name)
            };
            if domain.is_some_and(|owner| owners.len() != 1 || repeats(&owner)) {
                return Err(unsupported());
            }
            let source = domain.map_or("__secured".into(), |i| format!("dimension_{i}"));
            let aggregate = self.sql.expr(e)?;
            let text = format!(
                "(SELECT {aggregate} FROM {source}{})",
                ctx.conditions(plan, domain)?
            );
            return Ok(if domain.is_none() && self.batching() {
                self.gather(e, &aggregate, &text, ctx)?.unwrap_or(text)
            } else {
                text
            });
        }
        if e.kind == "field_ref" {
            return Err(unsupported());
        }
        if e.kind != "modify" {
            if let ("conditional", [test, yes, no]) = (e.kind.as_str(), e.children.as_slice())
                && let Some(passes) = self.decided(test, ctx)?
            {
                return self.render(if passes { yes } else { no }, ctx);
            }
            if let Some(lists) = self.sql.relabel_lists(e)? {
                let x = self.render(&e.children[0], ctx)?;
                return Ok(crate::sql::relabeled(&x, &lists));
            }
            let args = crate::sql::arguments(e, |child| self.render(child, ctx))?;
            return self.sql.combine(e, &args);
        }
        let base = &q.from_datasource;
        let only_fact = || e.fields().iter().all(|a| plan.owner(a) == Some(0));
        Ok(match (e.name.as_str(), e.children.as_slice()) {
            ("all_selected", [body]) => {
                let next = if e.entity.is_empty() {
                    if self.frame.is_some() {
                        return Err(unsupported());
                    }
                    self.filtered.clone()
                } else {
                    self.selected(ctx, &table_fields(plan, self.model, &e.entity)?)?
                };
                let next = self.aside(&e.op, ctx, next)?;
                self.render(body, &next)?
            }
            ("restore_filter", [body, fields @ ..])
                if !fields.is_empty() && fields.iter().all(|field| field.kind == "field_ref") =>
            {
                let target = fields.iter().map(|field| field.name.clone()).collect();
                let next = self.selected(ctx, &target)?;
                self.render(body, &next)?
            }
            ("add_filter", [body, predicate]) => {
                let mut target = BTreeSet::new();
                row_fields(predicate, &mut target);
                if target.is_empty() {
                    return Err(unsupported());
                }
                let test = self.row(predicate, ctx)?;
                let mut next = ctx.clone();
                next.terms.push((target, test));
                self.render(body, &next)?
            }
            ("reset_filter", [body, predicate, kept @ ..])
                if e.op == "except"
                    && !kept.is_empty()
                    && kept.iter().all(|field| field.kind == "field_ref") =>
            {
                let mut fields = BTreeSet::new();
                row_fields(predicate, &mut fields);
                let test = self.row(predicate, ctx)?;
                let mut target = table_fields(plan, self.model, &e.entity)?;
                for field in kept.iter().filter(|field| !fields.contains(&field.name)) {
                    target.remove(&field.name);
                }
                let mut next = ctx.without(&target)?;
                next.terms.push((fields, test));
                self.render(body, &next)?
            }
            ("reset_filter", [body, predicate, cleared @ ..])
                if e.op == "calendar"
                    && !cleared.is_empty()
                    && cleared.iter().all(|field| field.kind == "field_ref") =>
            {
                let mut fields = BTreeSet::new();
                row_fields(predicate, &mut fields);
                let cleared: BTreeSet<_> = cleared.iter().map(|f| f.name.clone()).collect();
                let dates = fields.difference(&cleared).cloned().collect();
                let test = self.row(predicate, ctx)?;
                let test = self.period(&e.op, &dates, test, ctx)?;
                let mut next = self.cleared(ctx, &e.entity)?.without(&cleared)?;
                next.terms.push((fields, test));
                self.render(body, &next)?
            }
            ("reset_filter" | "selected_filter", [body, predicate]) => {
                let mut fields = BTreeSet::new();
                row_fields(predicate, &mut fields);
                let mut test = self.row(predicate, ctx)?;
                if !e.op.is_empty() {
                    test = self.period(&e.op, &fields, test, ctx)?;
                }
                let mut next = if e.name == "reset_filter" {
                    self.cleared(ctx, &e.entity)?
                } else if e.entity.is_empty() {
                    self.selected(ctx, &fields)?
                } else {
                    self.selected(ctx, &table_fields(plan, self.model, &e.entity)?)?
                };
                next.terms.push((fields, test));
                self.render(body, &next)?
            }
            ("remove_filter", [body, kept @ ..])
                if e.op == "except"
                    && !e.entity.is_empty()
                    && !kept.is_empty()
                    && kept.iter().all(|field| field.kind == "field_ref") =>
            {
                let mut target = table_fields(plan, self.model, &e.entity)?;
                for field in kept {
                    target.remove(&field.name);
                }
                let next = ctx.without(&target)?;
                self.render(body, &next)?
            }
            ("remove_filter", [body, fields @ ..])
                if (fields.is_empty() || e.entity.is_empty())
                    && fields.iter().all(|field| field.kind == "field_ref") =>
            {
                let next = if fields.is_empty() {
                    self.cleared(ctx, &e.entity)?
                } else {
                    ctx.without(&fields.iter().map(|field| field.name.clone()).collect())?
                };
                let next = self.aside(&e.op, ctx, next)?;
                self.render(body, &next)?
            }
            ("prior_in_partition", [agg, key, order])
                if &e.entity == base
                    && agg.kind == "agg"
                    && only_fact()
                    && key.kind == "field_ref"
                    && order.kind == "field_ref" =>
            {
                let k = ident(&key.name)?;
                let rank = ident(&order.name)?;
                let current = ctx.conditions(plan, None)?;
                let bounds = format!(
                    "SELECT CASE WHEN count(distinct {k})=1 AND count({k})=count(*) THEN min({k}) END AS part_key,min({rank}) AS cutoff FROM __secured{current}"
                );
                format!(
                    "(SELECT {} FROM __secured CROSS JOIN ({bounds}) bounds WHERE part_key IS NULL OR ({k}=part_key AND coalesce({rank},0)<coalesce(cutoff,0)))",
                    self.sql.expr(agg)?
                )
            }
            ("average_rows", [agg])
                if &e.entity == base
                    && agg.kind == "agg"
                    && only_fact()
                    && matches!(agg.name.as_str(), "sum" | "min" | "max" | "avg") =>
            {
                let keys = plan
                    .aliases
                    .iter()
                    .filter(|((owner, _), _)| owner == base)
                    .map(|(_, a)| ident(a))
                    .collect::<ServiceResult<Vec<_>>>()?;
                if keys.is_empty() {
                    return Err(unsupported());
                }
                format!(
                    "(SELECT avg(row_value) FROM (SELECT {} OVER (PARTITION BY {}) AS row_value FROM __secured{}))",
                    self.sql.expr(agg)?,
                    keys.join(","),
                    ctx.conditions(plan, None)?
                )
            }
            ("avg_values" | "sum_values" | "min_values" | "max_values", [body, table]) => {
                let rows = self.rows(table, ctx)?;
                let (alias, value) = self.each(&rows, ctx, |this, next| this.render(body, next))?;
                let function = &e.name[..3];
                format!(
                    "(SELECT {function}(value) FROM (SELECT {value} AS value FROM ({}) r{alias}))",
                    rows.sql
                )
            }
            ("join_values", [body, table, separator, orders @ ..]) => {
                let separator = separator
                    .value
                    .as_str()
                    .filter(|text| separator.kind == "literal" && !text.contains('\0'))
                    .ok_or_else(unsupported)?;
                self.joined(body, table, separator, orders, ctx)?
            }
            ("rank_values", [body, current, table]) => {
                let (test, count) = match e.op.as_str() {
                    "desc_skip" => (">", "count(*)"),
                    "desc_dense" => (">", "count(DISTINCT value)"),
                    "asc_skip" => ("<", "count(*)"),
                    "asc_dense" => ("<", "count(DISTINCT value)"),
                    _ => return Err(unsupported()),
                };
                let current = self.score(current, ctx)?;
                let rows = self.rows(table, ctx)?;
                let (alias, value) = self.each(&rows, ctx, |this, next| this.score(body, next))?;
                let ahead = self.lift(format!(
                    "(SELECT {count} FROM (SELECT {value} AS value FROM ({}) r{alias}) WHERE value{test}{current})",
                    rows.sql
                ));
                format!("(coalesce({ahead},0)+1)")
            }
            ("row_value", [field]) if field.kind == "field_ref" => self
                .frames
                .iter()
                .rev()
                .find_map(|frame| {
                    let index = frame.keys.iter().position(|key| key == &field.name)?;
                    Some(format!("r{}.x{index}", frame.alias))
                })
                .ok_or_else(unsupported)?,
            ("outer_context", [value]) => self.outside(|this, ctx| this.render(value, ctx))?,
            ("fixed_text", [amount, _, _]) => {
                let amount = self.render(amount, ctx)?;
                self.sql.fixed_text(e, &amount)?
            }
            ("total" | "largest" | "smallest" | "mean", parts) if !parts.is_empty() => {
                let function = match e.name.as_str() {
                    "total" => "list_sum",
                    "largest" => "list_max",
                    "smallest" => "list_min",
                    _ => "list_avg",
                };
                let parts = parts
                    .iter()
                    .map(|part| self.render(part, ctx))
                    .collect::<ServiceResult<Vec<_>>>()?;
                format!("{function}([{}])", parts.join(","))
            }
            ("rank_listed", [current, parts @ ..]) if !parts.is_empty() => {
                let test = match e.op.as_str() {
                    "desc" => ">",
                    "asc" => "<",
                    _ => return Err(unsupported()),
                };
                let current = self.compared(current, ctx)?;
                let parts = parts
                    .iter()
                    .map(|part| self.compared(part, ctx))
                    .collect::<ServiceResult<Vec<_>>>()?;
                format!(
                    "list_extract(list_transform([struct_pack(n:={current},l:=[{}])],lambda v: CASE WHEN list_contains(v.l,0) AND list_count(v.l)<len(v.l) THEN error('Tied rows mix blanks and zeros') ELSE 1+len(list_filter(v.l,lambda x: coalesce(x,0){test}coalesce(v.n,0))) END),1)",
                    parts.join(",")
                )
            }
            ("unavailable", [_]) => {
                "error('This value has no exact result for blank or undefined arguments')".into()
            }
            ("in_scope", [field]) if field.kind == "field_ref" => {
                if q.group_by.contains(field) {
                    "TRUE".into()
                } else {
                    "FALSE".into()
                }
            }
            ("is_filtered" | "is_cross_filtered", [field]) if field.kind == "field_ref" => {
                let target = if e.name == "is_filtered" {
                    let derived = q
                        .filters
                        .iter()
                        .map(|filter| &filter.expression)
                        .chain(&q.group_by)
                        .any(|given| {
                            given.kind != "field_ref" && given.fields().contains(&field.name)
                        });
                    if derived {
                        return Err(unsupported());
                    }
                    BTreeSet::from([field.name.clone()])
                } else {
                    let owner = plan.owner(&field.name).ok_or_else(unsupported)?;
                    table_fields(plan, self.model, &plan.owners[owner])?
                };
                let found = ctx
                    .terms
                    .iter()
                    .any(|(fields, _)| !fields.is_disjoint(&target));
                String::from(if found { "TRUE" } else { "FALSE" })
            }
            ("replace_filter", [body, predicate]) => {
                let mut target = BTreeSet::new();
                row_fields(predicate, &mut target);
                if target.is_empty() {
                    return Err(unsupported());
                }
                for key in &target {
                    let owner = plan.owner(key).ok_or_else(unsupported)?;
                    if plan.detached.contains(&owner)
                        && (target.len() != 1 || has_active_link(self.model, &plan.owners[owner]))
                    {
                        return Err(unsupported());
                    }
                }
                let test = self.row(predicate, ctx)?;
                let mut cleared = target.clone();
                for key in &target {
                    if plan.calendar(self.model, key) {
                        let owner = plan.owner(key).ok_or_else(unsupported)?;
                        cleared.extend(table_fields(plan, self.model, &plan.owners[owner])?);
                    }
                }
                let mut next = ctx.without(&cleared)?;
                next.terms.push((target, test));
                self.render(body, &next)?
            }
            ("year_to_date", [body, key])
                if key.kind == "field_ref" && plan.calendar(self.model, &key.name) =>
            {
                let i = plan.owner(&key.name).ok_or_else(unsupported)?;
                let columns = plan
                    .aliases
                    .values()
                    .filter(|a| plan.owner(a) == Some(i))
                    .cloned()
                    .collect();
                let mut next = ctx.without(&columns)?;
                let day = format!("CAST({} AS DATE)", ident(&key.name)?);
                let anchor = format!(
                    "(SELECT MAX({day}) FROM dimension_{i}{})",
                    ctx.conditions(plan, Some(i))?
                );
                let anchor = if self.batching() && anchor.contains("g.") {
                    self.lift(anchor)
                } else {
                    anchor
                };
                next.terms.push((
                    columns,
                    format!("{day} BETWEEN CAST(date_trunc('year',{anchor}) AS DATE) AND {anchor}"),
                ));
                self.render(body, &next)?
            }
            ("selected_value", [key, alternate])
                if key.kind == "field_ref" && alternate.fields().is_empty() =>
            {
                if let Some(i) = q.group_by.iter().position(|g| g == key) {
                    let group = &self.current.terms[self.filtered.terms.len() + i].1;
                    if ctx.terms.iter().any(|(_, sql)| sql == group) {
                        return Ok(format!("g.k{i}"));
                    }
                }
                let owner = plan.owner(&key.name).ok_or_else(unsupported)?;
                let domain = if owner == 0 {
                    None
                } else if plan.detached.contains(&owner) || plan.standalone(owner) {
                    Some(owner)
                } else {
                    return Err(unsupported());
                };
                let table = domain.map_or("__secured".into(), |i| format!("dimension_{i}"));
                let x = ident(&key.name)?;
                format!(
                    "(SELECT CASE WHEN COUNT(DISTINCT {x})+coalesce(max(({x} IS NULL)::INT),0)=1 THEN min({x}) ELSE {} END FROM {table}{})",
                    self.sql.expr(alternate)?,
                    ctx.conditions(plan, domain)?
                )
            }
            ("multiple_round", [a, b]) => {
                let x = self.render(a, ctx)?;
                let y = self.render(b, ctx)?;
                format!(
                    "list_extract(list_transform([struct_pack(n:={x},s:={y})],lambda v: CASE WHEN v.s=0 THEN 0 WHEN sign(v.n)*sign(v.s)<0 THEN error('MROUND requires the same sign') ELSE round(v.n/v.s)*v.s END),1)"
                )
            }
            _ => return Err(unsupported()),
        })
    }
}
fn hidden_ranking(plan: &Plan) -> ServiceResult<Option<(&Expression, &Expression, u64)>> {
    let is_hidden = |p: &Predicate| {
        p.expression.kind == "modify"
            && p.expression.name == "rank_desc"
            && p.expression
                .children
                .first()
                .is_some_and(|key| !plan.query.group_by.contains(key))
    };
    if !plan.having.iter().any(is_hidden) {
        return Ok(None);
    }
    let [p] = plan.having.as_slice() else {
        return Err(unsupported());
    };
    let ([key, score], [count]) = (p.expression.children.as_slice(), p.values.as_slice()) else {
        return Err(unsupported());
    };
    let count = count
        .as_u64()
        .filter(|n| (1..=10000).contains(n))
        .ok_or_else(unsupported)?;
    let is_direct_sum = score.kind == "agg"
        && score.name == "sum"
        && matches!(score.children.as_slice(), [value] if value.kind == "field_ref" && plan.owner(&value.name) == Some(0));
    let is_related = key.kind == "field_ref"
        && plan
            .owner(&key.name)
            .is_some_and(|owner| !plan.detached.contains(&owner));
    if p.op != "lte" || !is_direct_sum || !is_related {
        return Err(unsupported());
    }
    Ok(Some((key, score, count)))
}
pub(crate) fn compile(
    plan: &Plan,
    model: &SemanticModel,
    sql: &mut Sql<'_>,
    ctes: &mut Vec<String>,
    names: &[String],
) -> ServiceResult<String> {
    let q = &plan.query;
    let mut filtered = Context::default();
    for p in &q.filters {
        filtered.terms.push((p.expression.fields(), sql.filter(p)?))
    }
    let hidden = hidden_ranking(plan)?;
    if let Some((key, score, count)) = hidden {
        let column = sql.expr(key)?;
        let score = sql.expr(score)?;
        let base = filtered.conditions(plan, None)?;
        ctes.push(format!("__ranked_keys AS (SELECT winner FROM (SELECT {column} AS winner,{score} AS score FROM __secured{base} GROUP BY 1) WHERE score IS NOT NULL QUALIFY rank() OVER (ORDER BY score DESC)<={count})"));
        filtered.terms.push((
            key.fields(),
            format!(
                "EXISTS (SELECT 1 FROM __ranked_keys WHERE winner IS NOT DISTINCT FROM {column})"
            ),
        ));
    }
    let mut current = filtered.clone();
    let mut group = Vec::new();
    let mut keys = Vec::new();
    let mut apart: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for (i, e) in q.group_by.iter().enumerate() {
        let col = sql.expr(e)?;
        let fields = e.fields();
        let mut owners = fields.iter().filter_map(|field| plan.owner(field));
        match owners.find(|owner| plan.detached.contains(owner)) {
            Some(owner) => apart.entry(owner).or_default(),
            None => &mut group,
        }
        .push(format!("{col} AS k{i}"));
        keys.push((format!("({col}) IS NOT DISTINCT FROM g.k{i}"), col.clone()));
        current
            .terms
            .push((fields, format!("({col}) IS NOT DISTINCT FROM g.k{i}")));
    }
    let driving = if !apart.is_empty() {
        let mut tables = Vec::new();
        if !group.is_empty() {
            tables.push(format!(
                "SELECT DISTINCT {} FROM __secured{}",
                group.join(","),
                filtered.conditions(plan, None)?
            ));
        }
        for (owner, columns) in &apart {
            tables.push(format!(
                "SELECT DISTINCT {} FROM dimension_{owner}{}",
                columns.join(","),
                filtered.conditions(plan, Some(*owner))?
            ));
        }
        let keys = (0..q.group_by.len())
            .map(|i| format!("k{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let listed = |text: &dyn Fn(usize, &String) -> String, separator: &str| {
            let parts = tables.iter().enumerate();
            parts
                .map(|(index, table)| text(index, table))
                .collect::<Vec<_>>()
                .join(separator)
        };
        format!(
            "WITH {},__size AS (SELECT CASE WHEN {}>{MAX_COMBINATIONS} THEN error('{TOO_MANY_COMBINATIONS}') ELSE TRUE END AS fits) SELECT {keys},row_number() OVER (ORDER BY {keys}) AS __snapshot_row FROM {} WHERE (SELECT fits FROM __size)",
            listed(
                &|index, table| format!("__apart_{index} AS MATERIALIZED ({table})"),
                ","
            ),
            listed(
                &|index, _| format!("(SELECT count(*)::DOUBLE FROM __apart_{index})"),
                "*"
            ),
            listed(&|index, _| format!("__apart_{index}"), " CROSS JOIN ")
        )
    } else if group.is_empty() {
        "SELECT 0 AS __snapshot_row".to_owned()
    } else {
        let ord = (1..=group.len())
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "SELECT {},min(__snapshot_row) AS __snapshot_row FROM __secured{} GROUP BY {ord}",
            group.join(","),
            filtered.conditions(plan, None)?
        )
    };
    ctes.push(format!("__groups AS ({driving})"));
    let mut compiler = Compiler {
        plan,
        model,
        sql,
        filtered,
        current: current.clone(),
        keys,
        rendered: HashMap::new(),
        layers: Vec::new(),
        levels: Vec::new(),
        frames: Vec::new(),
        frame: None,
        serial: 0,
        batches: Vec::new(),
    };
    let mut projection = Vec::new();
    for (item, name) in q.select.iter().zip(names) {
        projection.push(format!(
            "({}) AS {}",
            compiler.render(&item.expression, &current)?,
            ident(name)?
        ))
    }
    let mut predicates = Vec::new();
    let mut rank = String::new();
    let mut ranking = None;
    for p in &plan.having {
        if p.expression.kind == "modify" && p.expression.name == "rank_desc" {
            if hidden.is_some() {
                continue;
            }
            let [key, metric] = p.expression.children.as_slice() else {
                return Err(unsupported());
            };
            let [n] = p.values.as_slice() else {
                return Err(unsupported());
            };
            let n = n
                .as_u64()
                .filter(|n| (1..=10000).contains(n))
                .ok_or_else(unsupported)?;
            if p.op != "lte" || !rank.is_empty() {
                return Err(unsupported());
            }
            let i = q
                .group_by
                .iter()
                .position(|g| g == key)
                .ok_or_else(unsupported)?;
            let mut context = compiler.filtered.clone();
            context
                .terms
                .push(current.terms[compiler.filtered.terms.len() + i].clone());
            let score = compiler.render(metric, &context)?;
            ranking = Some((i, n, score));
            rank = format!(" SEMI JOIN winners w ON g.k{i} IS NOT DISTINCT FROM w.k{i}");
        } else {
            let measure = compiler.render(&p.expression, &current)?;
            predicates.push(match (p.op.as_str(), p.values.as_slice()) {
                ("is_not_null", []) => format!("({measure}) IS NOT NULL"),
                ("eq" | "ne" | "gt" | "gte" | "lt" | "lte", [v]) if v.is_number() => format!(
                    "coalesce(({measure}),0) {} {}",
                    match p.op.as_str() {
                        "eq" => "=",
                        "ne" => "<>",
                        "gt" => ">",
                        "gte" => ">=",
                        "lt" => "<",
                        _ => "<=",
                    },
                    compiler.sql.params.bind(&crate::dataset::scalar(v)?)?
                ),
                _ => return Err(unsupported()),
            })
        }
    }
    let mut groups = "__groups".to_owned();
    for level in 0..compiler.layers.len() {
        groups = compiler.level_ctes(level, &groups, ctes);
    }
    if let Some((i, n, score)) = ranking {
        ctes.push(format!(
            "scores AS (SELECT DISTINCT g.k{i},({score}) AS score FROM {groups} g)"
        ));
        ctes.push(format!("winners AS (SELECT k{i} FROM scores QUALIFY rank() OVER (ORDER BY score DESC NULLS LAST)<={n})"));
    }
    let tests = if predicates.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", predicates.join(" AND "))
    };
    selection(
        compiler.sql,
        names,
        &projection,
        &format!("{groups} g{rank}{tests}"),
        Some("g.__snapshot_row"),
        &q.omitted_when_blank(),
    )
}

#[cfg(test)]
mod tests {
    use crate::tests::{Reads, engine, principal, query, storage};
    use crate::{QueryService, decode_dataset};
    use serde_json::{Value, json};
    use std::sync::Arc;

    fn field(entity: &str, name: &str) -> Value {
        json!({"kind":"field_ref","entity":entity,"name":name})
    }

    fn literal(value: Value) -> Value {
        json!({"kind":"literal","value":value})
    }

    fn agg(name: &str, inner: Value) -> Value {
        json!({"kind":"agg","name":name,"children":[inner]})
    }

    fn compare(op: &str, left: Value, right: Value) -> Value {
        json!({"kind":"binary","op":op,"children":[left,right]})
    }

    fn modify(name: &str, entity: &str, op: &str, children: Value) -> Value {
        json!({"kind":"modify","name":name,"entity":entity,"op":op,"children":children})
    }

    fn total() -> Value {
        agg("sum", field("Sales", "Amount"))
    }

    fn rows_of(entity: &str) -> Value {
        json!({"kind":"agg","name":"sum","entity":entity,"children":[literal(json!(1)),literal(json!(true))]})
    }

    async fn run(groups: Value, filters: Value, measures: &[(&str, Value)]) -> Option<Value> {
        let model = json!({
            "entities":[
                {"name":"Sales","fields":[{"name":"Day"},{"name":"Item"},{"name":"Amount"}]},
                {"name":"Date","fields":[{"name":"Day","data_type":"date"},{"name":"Month"}]},
                {"name":"Launch","fields":[{"name":"Day","data_type":"date"},{"name":"Season"}]},
                {"name":"Product","fields":[{"name":"Item"},{"name":"Color"},{"name":"Launched","data_type":"date"}]}],
            "relationships":[
                {"from_entity":"Product","to_entity":"Launch","from_fields":["Launched"],"to_fields":["Day"]},
                {"from_entity":"Sales","to_entity":"Date","from_fields":["Day"],"to_fields":["Day"]},
                {"from_entity":"Sales","to_entity":"Product","from_fields":["Item"],"to_fields":["Item"]}]
        });
        let first: chrono::NaiveDate = "2023-01-01".parse().unwrap();
        let days: Vec<_> = first
            .iter_days()
            .take(120)
            .map(|day| json!({"Day":day.to_string(),"Month":day.format("%m").to_string()}))
            .collect();
        let dates = |count: usize| -> serde_json::Map<String, Value> {
            (0..count)
                .map(|row| (row.to_string(), json!({"Day":"date"})))
                .collect()
        };
        let sales = json!({"columns":["Day","Item","Amount"],"rows":[
            {"Day":"2023-01-05","Item":1,"Amount":10},{"Day":"2023-01-31","Item":2,"Amount":1},
            {"Day":"2023-02-05","Item":1,"Amount":20},{"Day":"2023-03-31","Item":2,"Amount":4}],
            "scalar_encoding_version":1,"scalar_types":dates(4)});
        let date = json!({"columns":["Day","Month"],"rows":days,
            "scalar_encoding_version":1,"scalar_types":dates(120)});
        let launched = json!({"Launched":"date"});
        let product = json!({"columns":["Item","Color","Launched"],"rows":[
            {"Item":1,"Color":"red","Launched":"2023-01-01"},
            {"Item":2,"Color":"blue","Launched":"2023-01-02"},
            {"Item":3,"Color":"blue","Launched":"2023-01-03"}],
            "scalar_encoding_version":1,"scalar_types":{"0":launched,"1":launched,"2":launched}});
        let launch = json!({"columns":["Day","Season"],"rows":[
            {"Day":"2023-01-01","Season":"a"},{"Day":"2023-01-02","Season":"b"},{"Day":"2023-01-03","Season":"c"}],
            "scalar_encoding_version":1,"scalar_types":dates(3)});
        let root = tempfile::tempdir().unwrap();
        let store = storage(&root);
        let mut snapshots = Vec::new();
        for (name, data) in [
            ("Sales", &sales),
            ("Date", &date),
            ("Product", &product),
            ("Launch", &launch),
        ] {
            let data = decode_dataset(data, name).unwrap();
            snapshots.push(store.prepare("tenant", name, data, None).await.unwrap());
        }
        let reads = Arc::new(Reads::new(snapshots, model, false));
        let service = QueryService::new(reads, Some(store), engine(&root, 200), 200).unwrap();
        let mut select: Vec<_> = groups
            .as_array()
            .unwrap()
            .iter()
            .map(|group| json!({"alias":group["name"],"expression":group}))
            .collect();
        select.extend(
            measures
                .iter()
                .map(|(alias, expression)| json!({"alias":alias,"expression":expression})),
        );
        let query = query(
            json!({"from_datasource":"Sales","group_by":groups,"filters":filters,
            "select":select}),
        );
        let result = service
            .execute_query("tenant", "v1", query, Some(&principal("u")), None)
            .await
            .ok()?;
        Some(result.encode().unwrap()["rows"].clone())
    }

    #[tokio::test]
    async fn hidden_rank_keeps_ties_after_security_and_filters() {
        let root = tempfile::tempdir().unwrap();
        let store = storage(&root);
        let snap = store
            .prepare("tenant", "fact", crate::tests::dataset(), None)
            .await
            .unwrap();
        let reads = Arc::new(Reads::new(vec![snap], crate::tests::security(), false));
        let service = QueryService::new(reads, Some(store), engine(&root, 10), 10).unwrap();
        let amount = field("fact", "amount");
        let sum = agg("sum", amount.clone());
        let rank = modify("rank_desc", "", "", json!([field("fact", "k"), sum]));
        for (low, expected) in [(2, 10), (3, 5)] {
            let q = query(
                json!({"from_datasource":"fact","select":[{"alias":"total","expression":sum}],
                "filters":[{"op":"lte","values":[1],"expression":rank},
                           {"op":"gte","values":[low],"expression":amount}]}),
            );
            let rows = service
                .execute_query("tenant", "v1", q, Some(&principal("u")), None)
                .await
                .unwrap();
            assert_eq!(rows.encode().unwrap()["rows"], json!([{"total":expected}]));
        }
    }

    #[tokio::test]
    async fn hidden_rank_counts_blank_keys_and_drops_blank_sums() {
        let root = tempfile::tempdir().unwrap();
        let store = storage(&root);
        let data = decode_dataset(
            &json!({"columns":["k","amount"],"rows":[{"k":null,"amount":5},{"k":null,"amount":2},
                {"k":"a","amount":1},{"k":"b","amount":null},{"k":"c","amount":0}]}),
            "fact",
        )
        .unwrap();
        let snap = store.prepare("tenant", "fact", data, None).await.unwrap();
        let model = json!({"entities":[{"name":"fact","fields":[{"name":"k"},{"name":"amount"}]}]});
        let reads = Arc::new(Reads::new(vec![snap], model, false));
        let service = QueryService::new(reads, Some(store), engine(&root, 10), 10).unwrap();
        let sum = agg("sum", field("fact", "amount"));
        let rank = modify("rank_desc", "", "", json!([field("fact", "k"), sum]));
        for (count, total, rows) in [(1, 7, 2), (2, 8, 3), (4, 8, 4)] {
            let q = query(json!({"from_datasource":"fact",
                "select":[{"alias":"total","expression":sum},{"alias":"rows","expression":rows_of("fact")}],
                "filters":[{"op":"lte","values":[count],"expression":rank}]}));
            let found = service
                .execute_query("tenant", "v1", q, Some(&principal("u")), None)
                .await
                .unwrap();
            assert_eq!(
                found.encode().unwrap()["rows"],
                json!([{"total":total,"rows":rows}])
            );
        }
    }

    #[tokio::test]
    async fn hidden_rank_filters_related_groups_and_refuses_other_rankings() {
        let color = field("Product", "Color");
        let rank = |key: Value| json!({"op":"lte","values":[1],"expression":modify("rank_desc", "", "", json!([key, total()]))});
        let item = rank(field("Product", "Item"));
        let every = modify("remove_filter", "Product", "", json!([total()]));
        let measures = [("total", total()), ("every", every)];
        let red = json!([{"Color":"red","total":30,"every":35}]);
        assert_eq!(
            run(json!([color]), json!([item]), &measures).await,
            Some(red)
        );
        let blue = json!({"op":"eq","expression":color,"values":["blue"]});
        assert_eq!(
            run(json!([color]), json!([item, blue]), &measures[..1]).await,
            Some(json!([{"Color":"blue","total":5}]))
        );
        let above = json!({"op":"gt","expression":total(),"values":[1]});
        for other in [rank(field("Date", "Month")), rank(color.clone()), above] {
            assert_eq!(
                run(json!([color]), json!([item, other]), &measures).await,
                None
            );
        }
    }

    #[tokio::test]
    async fn selected_rows_of_one_table_keep_the_other_groups() {
        let color = field("Product", "Color");
        let month = field("Date", "Month");
        let chosen = json!([{"op":"in","expression":month,"values":["01","02"]}]);
        let known = compare("ne", month.clone(), literal(json!("02")));
        let rows = run(
            json!([color, month]),
            chosen,
            &[
                (
                    "chosen",
                    modify("all_selected", "Date", "", json!([total()])),
                ),
                (
                    "every",
                    modify("remove_filter", "Date", "", json!([total()])),
                ),
                (
                    "others",
                    modify("selected_filter", "Date", "", json!([total(), known])),
                ),
                ("visual", modify("all_selected", "", "", json!([total()]))),
                ("nothing", modify("remove_filter", "", "", json!([total()]))),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            rows,
            json!([
                {"Color":"red","Month":"01","chosen":30,"every":30,"others":10,"visual":31,"nothing":35},
                {"Color":"blue","Month":"01","chosen":1,"every":5,"others":1,"visual":31,"nothing":35},
                {"Color":"red","Month":"02","chosen":30,"every":30,"others":10,"visual":31,"nothing":35}
            ])
        );
    }

    #[tokio::test]
    async fn grouped_aggregates_skip_invalid_values_outside_the_measure_filter() {
        let item = field("Sales", "Item");
        let first = compare("eq", item, literal(json!(1)));
        let text = json!({"kind":"conditional","data_type":"string","children":[first,literal(json!("3")),literal(json!("3.5"))]});
        let whole = json!({"kind":"func","name":"to_integer","op":"exact","children":[text]});
        let sum = agg("sum", whole);
        let filtered = modify("add_filter", "", "", json!([sum, first]));
        let groups = json!([field("Product", "Color")]);
        assert_eq!(
            run(groups.clone(), json!([]), &[("value", filtered)]).await,
            Some(json!([{"Color":"red","value":6},{"Color":"blue","value":null}]))
        );
        let all = modify("remove_filter", "Date", "", json!([sum]));
        assert!(run(groups, json!([]), &[("value", all)]).await.is_none());
    }

    #[tokio::test]
    async fn a_filter_that_every_measure_removes_leaves_the_query_valid() {
        let rows = run(
            json!([]),
            json!([{"op":"in","expression":field("Product","Color"),"values":["blue","red"]}]),
            &[("every", modify("remove_filter", "", "", json!([total()])))],
        )
        .await
        .unwrap();
        assert_eq!(rows, json!([{"every":35}]));
    }

    #[tokio::test]
    async fn tables_and_unused_dimensions_are_counted_and_cleared_on_their_own() {
        let either = compare(
            "or",
            compare("eq", field("Product", "Color"), literal(json!("red"))),
            compare("eq", field("Product", "Item"), literal(json!(2))),
        );
        let rows = run(
            json!([]),
            json!([{"op":"eq","expression":field("Product","Color"),"values":["blue"]}]),
            &[
                ("products", rows_of("Product")),
                ("sales", rows_of("Sales")),
                (
                    "dates",
                    modify("remove_filter", "Date", "", json!([total()])),
                ),
                (
                    "pair",
                    modify("replace_filter", "", "", json!([total(), either])),
                ),
            ],
        )
        .await
        .unwrap();
        assert_eq!(rows, json!([{"products":2,"sales":2,"dates":5,"pair":35}]));
    }

    fn previous_month(shape: &str) -> Value {
        let day = || field("Date", "Day");
        let func =
            |name: &str, children: Value| json!({"kind":"func","name":name,"children":children});
        let start = func(
            "date_trunc",
            json!([agg("min", day()), literal(json!("month"))]),
        );
        let low = func(
            "date_add",
            json!([start, literal(json!("months")), literal(json!(-1))]),
        );
        let range = compare(
            "and",
            compare("ge", day(), low),
            compare("lt", day(), start),
        );
        modify("reset_filter", "Date", shape, json!([total(), range]))
    }

    #[tokio::test]
    async fn shifted_periods_need_a_calendar_and_contiguous_dates() {
        let month = field("Date", "Month");
        let rows = run(
            json!([month]),
            json!([]),
            &[("before", previous_month("shifted"))],
        )
        .await
        .unwrap();
        assert_eq!(
            rows,
            json!([{"Month":"01","before":null},{"Month":"02","before":11},{"Month":"03","before":20}])
        );
        let gap = json!([{"op":"in","expression":month,"values":["01","03"]}]);
        assert!(
            run(json!([]), gap, &[("before", previous_month("shifted"))])
                .await
                .is_none()
        );
        let mut other = previous_month("calendar");
        other["children"][1] = compare("eq", field("Date", "Month"), literal(json!("01")));
        assert!(
            run(json!([]), json!([]), &[("before", other)])
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_calendar_behind_another_lookup_shifts_the_dates() {
        let day = field("Launch", "Day");
        let moved = |name: &str, days: i64| {
            json!({"kind":"func","name":"date_add","children":[
                agg(name, day.clone()), literal(json!("days")), literal(json!(days))]})
        };
        let range = compare(
            "and",
            compare("ge", day.clone(), moved("min", -1)),
            compare("lt", day.clone(), moved("max", 0)),
        );
        let before = |shape: &str| {
            let children = json!([total(), range]);
            [("before", modify("reset_filter", "Launch", shape, children))]
        };
        let season = |names: Value| json!([{"op":"in","expression":field("Launch","Season"),"values":names}]);
        for (chosen, expected) in [(json!(["b"]), 30), (json!(["b", "c"]), 35)] {
            assert_eq!(
                run(json!([]), season(chosen), &before("contiguous")).await,
                Some(json!([{"before":expected}]))
            );
        }
        let gap = run(json!([]), season(json!(["a", "c"])), &before("contiguous")).await;
        assert_eq!(gap, None);
    }

    #[tokio::test]
    async fn rows_are_kept_when_their_key_is_among_the_values_of_the_context() {
        let item = field("Product", "Item");
        let color = field("Product", "Color");
        let day = field("Date", "Day");
        let among =
            |column: &Value, table: &Value| modify("among_values", "", "", json!([column, table]));
        let sold = field("Sales", "Item");
        let rows = run(
            json!([color]),
            json!([{"op":"eq","expression":field("Date","Month"),"values":["01"]}]),
            &[
                (
                    "same",
                    modify(
                        "reset_filter",
                        "",
                        "",
                        json!([total(), among(&sold, &item)]),
                    ),
                ),
                (
                    "days",
                    modify(
                        "reset_filter",
                        "Date",
                        "",
                        json!([total(), among(&day, &day)]),
                    ),
                ),
            ],
        )
        .await;
        assert_eq!(
            rows,
            Some(json!([
                {"Color":"red","same":30,"days":10},
                {"Color":"blue","same":5,"days":1}
            ]))
        );
    }

    #[tokio::test]
    async fn cleared_contexts_forget_the_group_and_keep_later_filters() {
        let item = field("Sales", "Item");
        let month = field("Date", "Month");
        let is_item = |id: i64| compare("eq", field("Sales", "Item"), literal(json!(id)));
        let latest = json!({"kind":"agg","name":"max","entity":"Sales","children":[item]});
        let is_latest = compare("eq", item.clone(), latest);
        let chosen = modify(
            "selected_value",
            "",
            "",
            json!([item, literal(json!(null))]),
        );
        let rows = run(
            json!([item]),
            json!([{"op":"eq","expression":month,"values":["01"]}]),
            &[
                (
                    "second",
                    modify("replace_filter", "", "", json!([chosen, is_item(2)])),
                ),
                (
                    "first",
                    modify("reset_filter", "", "", json!([total(), is_item(1)])),
                ),
                (
                    "latest",
                    modify("reset_filter", "", "", json!([total(), is_latest])),
                ),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            rows,
            json!([{"Item":1,"second":2,"first":30,"latest":30},{"Item":2,"second":2,"first":30,"latest":5}])
        );
        let january = |entity: &str| {
            let body = modify("remove_filter", entity, "aside", json!([total()]));
            let test = compare("eq", field("Date", "Month"), literal(json!("01")));
            modify("reset_filter", "Date", "", json!([body, test]))
        };
        let rows = run(json!([]), json!([]), &[("kept", january("Product"))]).await;
        assert_eq!(rows, Some(json!([{"kept":11}])));
        let lost = run(json!([]), json!([]), &[("kept", january("Sales"))]).await;
        assert!(lost.is_none());
    }

    fn over(name: &str, body: Value, table: &Value) -> Value {
        modify(name, "", "", json!([body, table]))
    }

    #[tokio::test]
    async fn values_are_joined_and_ranked_in_their_context() {
        let color = field("Product", "Color");
        let every = modify("table_values", "", "all", json!([color]));
        let shown = modify("row_value", "", "", json!([color]));
        let reversed = modify("descending", "", "", json!([shown]));
        let separator = literal(json!(", "));
        let joined = |table: &Value, order: &Value| {
            modify(
                "join_values",
                "",
                "",
                json!([shown, table, separator, order]),
            )
        };
        let place =
            |shape: &str| modify("rank_values", "", shape, json!([total(), total(), every]));
        let rows = run(
            json!([color]),
            json!([]),
            &[
                ("every", joined(&every, &shown)),
                ("own", joined(&color, &shown)),
                ("reversed", joined(&every, &reversed)),
                ("place", place("desc_skip")),
                ("last", place("asc_dense")),
                ("mean", over("avg_values", total(), &every)),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            rows,
            json!([
                {"Color":"red","every":"blue, red","own":"red","reversed":"red, blue","place":1,"last":2,"mean":17.5},
                {"Color":"blue","every":"blue, red","own":"blue","reversed":"red, blue","place":2,"last":1,"mean":17.5}
            ])
        );
        let unordered = modify("join_values", "", "", json!([shown, every, separator]));
        assert_eq!(
            run(json!([]), json!([]), &[("every", unordered)]).await,
            Some(json!([{"every":"blue, red"}]))
        );
    }

    fn first(key: Value, column: Option<Value>, measure: Value, descending: bool) -> Value {
        let known = compare("ne", measure.clone(), literal(Value::Null));
        let rows = modify("table_values", "", "", json!([key]));
        let competing = modify("filter_values", "", "", json!([rows, known]));
        let order = if descending {
            modify("descending", "", "", json!([measure]))
        } else {
            measure.clone()
        };
        let top = modify(
            "top_values",
            "",
            "",
            json!([competing, literal(json!(1)), order]),
        );
        let kept = modify("among_values", "", "", json!([key, top]));
        let shown = column.map_or(measure, |column| {
            let value = modify("row_value", "", "", json!([column]));
            let rows = modify("table_values", "", "", json!([column]));
            modify("min_values", "", "", json!([value, rows]))
        });
        modify("add_filter", "", "", json!([shown, kept]))
    }

    #[tokio::test]
    async fn the_first_group_shows_its_name_and_the_measure_of_every_tied_key() {
        let item = field("Product", "Item");
        let color = field("Product", "Color");
        let launched = field("Product", "Launched");
        let over_amount =
            |low: i64| json!([{"op":"gte","values":[low],"expression":field("Sales", "Amount")}]);
        let in_month =
            |month: &str| json!([{"op":"eq","values":[month],"expression":field("Date", "Month")}]);
        for (filters, descending, expected) in [
            (
                json!([]),
                true,
                json!({"name":"red","value":30,"tied":"blue","rows":4,"day":"2023-01-01"}),
            ),
            (
                json!([]),
                false,
                json!({"name":"blue","value":5,"tied":"blue","rows":4,"day":"2023-01-02"}),
            ),
            (
                over_amount(5),
                false,
                json!({"name":"red","value":30,"tied":"red","rows":2,"day":"2023-01-01"}),
            ),
            (
                in_month("03"),
                true,
                json!({"name":"blue","value":4,"tied":"blue","rows":1,"day":"2023-01-02"}),
            ),
            (
                in_month("04"),
                true,
                json!({"name":null,"value":null,"tied":null,"rows":null,"day":null}),
            ),
        ] {
            let count = rows_of("Sales");
            let measures = [
                (
                    "name",
                    first(color.clone(), Some(color.clone()), total(), descending),
                ),
                ("value", first(color.clone(), None, total(), descending)),
                (
                    "tied",
                    first(item.clone(), Some(color.clone()), count.clone(), descending),
                ),
                ("rows", first(item.clone(), None, count, descending)),
                (
                    "day",
                    first(item.clone(), Some(launched.clone()), total(), descending),
                ),
            ];
            assert_eq!(
                run(json!([]), filters.clone(), &measures).await,
                Some(json!([expected])),
                "{filters} {descending}"
            );
        }
    }

    #[tokio::test]
    async fn ties_share_a_rank_and_stay_in_the_top_rows() {
        let month = field("Date", "Month");
        let every = modify("table_values", "", "all", json!([month]));
        let count = agg("count", field("Sales", "Amount"));
        let falling = modify("descending", "", "", json!([count]));
        let best = |limit: i64| {
            let rows = json!([every, literal(json!(limit)), falling]);
            over("sum_values", total(), &modify("top_values", "", "", rows))
        };
        let large = json!([every, compare("gt", total(), literal(json!(10)))]);
        let large = modify("filter_values", "", "", large);
        let place = json!([count, count, every]);
        let rows = run(
            json!([month]),
            json!([]),
            &[
                ("first", best(1)),
                ("second", best(2)),
                ("large", over("sum_values", total(), &large)),
                ("place", modify("rank_values", "", "desc_skip", place)),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            rows,
            json!([
                {"Month":"01","first":11,"second":35,"large":31,"place":1},
                {"Month":"02","first":11,"second":35,"large":31,"place":2},
                {"Month":"03","first":11,"second":35,"large":31,"place":2}
            ])
        );
    }

    #[tokio::test]
    async fn iterated_rows_see_their_value_and_the_outer_context() {
        let color = field("Product", "Color");
        let month = field("Date", "Month");
        let outer = modify("outer_context", "", "", json!([total()]));
        let rest = compare("sub", outer, total());
        let current = modify("row_value", "", "", json!([month]));
        let january = compare("eq", current, literal(json!("01")));
        let january = json!({"kind":"conditional","children":[january,total(),literal(json!(0))]});
        let named = |name: &str| {
            let mut test = compare("eq", color.clone(), literal(json!(name)));
            test["data_type"] = json!("string");
            let part = modify("replace_filter", "", "", json!([total(), test]));
            modify("total", "", "", json!([part, literal(json!(null))]))
        };
        let rows = run(
            json!([color]),
            json!([]),
            &[
                ("rest", over("max_values", rest, &month)),
                ("january", over("sum_values", january, &month)),
                ("cased", named("RED")),
                ("missing", named("green")),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            rows,
            json!([
                {"Color":"red","rest":20,"january":10,"cased":30,"missing":null},
                {"Color":"blue","rest":4,"january":1,"cased":30,"missing":null}
            ])
        );
    }

    #[tokio::test]
    async fn rounded_values_move_away_from_zero_and_undefined_ones_fail() {
        let color = field("Product", "Color");
        let share = compare("div", total(), literal(json!(8)));
        let rounded =
            json!({"kind":"func","name":"round","op":"away","children":[share,literal(json!(2))]});
        let fixed = |digits: i64, factor: i64| {
            let children = json!([share, literal(json!(digits)), literal(json!(factor))]);
            modify("fixed_text", "", "", children)
        };
        let guarded = |op: &str| {
            let test = compare(op, total(), literal(json!(0)));
            let undefined = modify("unavailable", "", "", json!([literal(json!(null))]));
            json!({"kind":"conditional","children":[test,total(),undefined]})
        };
        let rows = run(
            json!([color]),
            json!([]),
            &[
                ("rounded", rounded),
                ("text", fixed(2, 1)),
                ("percent", fixed(0, 100)),
                ("guarded", guarded("gt")),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            rows,
            json!([
                {"Color":"red","rounded":3.75,"text":"3.75","percent":"375","guarded":30},
                {"Color":"blue","rounded":0.63,"text":"0.63","percent":"63","guarded":5}
            ])
        );
        let failed = run(json!([]), json!([]), &[("guarded", guarded("lt"))]).await;
        assert!(failed.is_none());
    }

    #[tokio::test]
    async fn listed_values_are_reduced_ranked_and_cut() {
        let color = field("Product", "Color");
        let listed = |name: &str| {
            let parts = json!([total(), literal(json!(7)), literal(json!(null))]);
            modify(name, "", "", parts)
        };
        let place = json!([total(), total(), literal(json!(7)), literal(json!(20))]);
        let word = json!({"kind":"func","name":"to_string","children":[literal(json!("abcd"))]});
        let count = agg("count", field("Sales", "Amount"));
        let cut = json!({"kind":"func","name":"substring","op":"counted",
            "children":[word,literal(json!(0)),count]});
        let last = agg("max", field("Sales", "Day"));
        let part = |name: &str| json!({"kind":"func","name":name,"children":[last]});
        let rows = run(
            json!([color]),
            json!([]),
            &[
                ("largest", listed("largest")),
                ("smallest", listed("smallest")),
                ("mean", listed("mean")),
                ("place", modify("rank_listed", "", "desc", place)),
                ("cut", cut),
                ("month", part("month")),
                ("hour", part("hour")),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            rows,
            json!([
                {"Color":"red","largest":30,"smallest":7,"mean":18.5,"place":1,"cut":"ab","month":2,"hour":0},
                {"Color":"blue","largest":7,"smallest":5,"mean":6.0,"place":3,"cut":"ab","month":3,"hour":0}
            ])
        );
        let mixed = json!([total(), total(), literal(json!(0)), literal(json!(null))]);
        let mixed = modify("rank_listed", "", "desc", mixed);
        let failed = run(json!([]), json!([]), &[("place", mixed)]).await;
        assert!(failed.is_none());
    }

    #[tokio::test]
    async fn grouped_rows_of_the_visual_are_ranked_and_searched() {
        let color = field("Product", "Color");
        let month = field("Date", "Month");
        let pairs = modify("table_values", "Sales", "selected", json!([color, month]));
        let falling = modify("descending", "", "", json!([total()]));
        let best = modify(
            "top_values",
            "",
            "",
            json!([pairs, literal(json!(2)), falling]),
        );
        let current = modify(
            "selected_value",
            "",
            "",
            json!([color, literal(json!(null))]),
        );
        let current = modify("outer_context", "", "", json!([current]));
        let same = compare("eq", modify("row_value", "", "", json!([color])), current);
        let found = modify("filter_values", "", "", json!([best, same]));
        let rows = run(
            json!([color]),
            json!([{"op":"in","expression":month,"values":["01","02"]}]),
            &[
                ("found", over("sum_values", literal(json!(1)), &found)),
                ("best", over("min_values", total(), &best)),
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            rows,
            json!([
                {"Color":"red","found":2,"best":10},
                {"Color":"blue","found":null,"best":10}
            ])
        );
    }
}
