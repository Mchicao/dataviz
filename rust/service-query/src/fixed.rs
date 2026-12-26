use crate::{
    Expression, Predicate, QuerySpec, SemanticModel,
    errors::*,
    relationships::Source,
    sql::{Bindings, Sql, arguments, ident},
};
use dataviz_dataset_snapshot::PhysicalField;
use dataviz_service_core::ServiceResult;
use std::collections::BTreeSet;

pub(crate) const FIRST_ROW: &str = "first_row";
pub(crate) const FIRST_VALUE: &str = "first";

pub(crate) fn contains(e: &Expression, kinds: &[&str]) -> bool {
    let mut found = false;
    e.walk(&mut |e| found |= kinds.contains(&e.kind.as_str()));
    found
}

fn same_within(e: &Expression, dimensions: &mut Vec<Expression>) -> bool {
    match e.kind.as_str() {
        "lod" if e.name == "fixed" => {
            for dimension in e.children.iter().skip(1) {
                if !dimensions.contains(dimension) {
                    dimensions.push(dimension.clone());
                }
            }
            true
        }
        "lod" => e.name == "exclude",
        "literal" | "parameter_ref" => true,
        "func" | "conditional" | "binary" | "unary" => {
            e.children.iter().all(|e| same_within(e, dimensions))
        }
        _ => false,
    }
}

fn count_once(e: &mut Expression) -> ServiceResult<()> {
    if e.kind != "agg" {
        return e.children.iter_mut().try_for_each(count_once);
    }
    let mut dimensions = Vec::new();
    let once = e.children.first().is_some_and(|operand| {
        contains(operand, &["lod"]) && same_within(operand, &mut dimensions)
    });
    if !once {
        return Ok(());
    }
    if e.children.len() > 1 {
        return Err(unsupported());
    }
    e.children.push(Expression {
        kind: FIRST_ROW.into(),
        children: dimensions,
        ..Default::default()
    });
    Ok(())
}

fn detach(e: &mut Expression, per_row: bool, totals: &mut Vec<Expression>, start: usize) {
    if e.kind == "lod" && e.name == "fixed" {
        let known = totals[start..].iter().position(|total| total == e);
        let index = known.map_or(totals.len(), |i| start + i);
        let field = Expression::field(&column(index));
        let value = if per_row {
            field
        } else {
            Expression {
                kind: "lod".into(),
                name: FIRST_VALUE.into(),
                children: vec![field],
                ..Default::default()
            }
        };
        let total = std::mem::replace(e, value);
        if known.is_none() {
            totals.push(total);
        }
        return;
    }
    let per_row = per_row || matches!(e.kind.as_str(), "agg" | "lod");
    for child in &mut e.children {
        detach(child, per_row, totals, start);
    }
}

fn column(index: usize) -> String {
    format!("__snapshot_fixed_{index}")
}

pub(crate) fn over(sql: &mut Sql<'_>, e: &Expression, window: &str) -> ServiceResult<String> {
    if e.kind == "agg" {
        return Ok(format!("{} OVER ({window})", sql.expr(e)?));
    }
    if !contains(e, &["agg"]) {
        return sql.expr(e);
    }
    let args = arguments(e, |child| over(sql, child, window))?;
    sql.combine(e, &args)
}

pub(crate) fn partition(sql: &mut Sql<'_>, keys: &[Expression]) -> ServiceResult<String> {
    let columns = keys
        .iter()
        .map(|key| sql.expr(key))
        .collect::<ServiceResult<Vec<_>>>()?;
    Ok(if columns.is_empty() {
        String::new()
    } else {
        format!("PARTITION BY {}", columns.join(","))
    })
}

pub(crate) fn rewrite(
    q: &QuerySpec,
    table: &str,
    source: &mut Source,
    params: &mut Bindings,
) -> ServiceResult<Option<(QuerySpec, String)>> {
    let mut expressions = q
        .select
        .iter()
        .map(|item| &item.expression)
        .chain(&q.group_by)
        .chain(q.filters.iter().map(|filter| &filter.expression));
    if !expressions.any(|e| contains(e, &["lod"])) {
        return Ok(None);
    }
    let mut query = q.clone();
    let mut totals = Vec::new();
    for filter in query.filters.iter_mut().filter(|p| p.context) {
        detach(&mut filter.expression, true, &mut totals, 0);
    }
    let start = totals.len();
    let plain_context =
        |filter: &Predicate| filter.context && !contains(&filter.expression, &["lod"]);
    if start > 0 && q.filters.iter().any(plain_context) {
        return Err(unsupported());
    }
    for item in &mut query.select {
        let grouped = q.group_by.contains(&item.expression);
        count_once(&mut item.expression)?;
        detach(&mut item.expression, grouped, &mut totals, start);
    }
    for key in &mut query.group_by {
        detach(key, true, &mut totals, start);
    }
    for filter in query.filters.iter_mut().filter(|p| !p.context) {
        detach(&mut filter.expression, true, &mut totals, start);
    }
    if totals.is_empty() {
        return Ok(Some((query, table.to_owned())));
    }
    let mut data = table.to_owned();
    for (offset, stage) in [(0, &totals[..start]), (start, &totals[start..])] {
        if stage.is_empty() {
            continue;
        }
        data = stage_sql(
            if offset == 0 { q } else { &query },
            &data,
            source,
            params,
            stage,
            offset,
        )?;
    }
    Ok(Some((query, data)))
}

fn stage_sql(
    q: &QuerySpec,
    table: &str,
    source: &mut Source,
    params: &mut Bindings,
    totals: &[Expression],
    offset: usize,
) -> ServiceResult<String> {
    let mut sql = Sql {
        fields: &source.fields,
        params,
        query: q,
    };
    let mut before = Vec::new();
    for filter in q
        .filters
        .iter()
        .filter(|filter| filter.context && !contains(&filter.expression, &["lod"]))
    {
        before.push(format!("({})", sql.filter(filter)?));
    }
    let mut columns = Vec::new();
    let mut fields = Vec::new();
    for (index, total) in totals.iter().enumerate() {
        let (body, keys) = total.children.split_first().ok_or_else(unsupported)?;
        if !contains(body, &["agg"]) || total.children.iter().any(|e| contains(e, &["lod"])) {
            return Err(unsupported());
        }
        let name = column(offset + index);
        let window = partition(&mut sql, keys)?;
        columns.push(format!(
            "{} AS {}",
            over(&mut sql, body, &window)?,
            ident(&name)?
        ));
        fields.push(PhysicalField {
            name,
            physical_type: sql.kind(body).ok_or_else(unsupported)?,
            nullable: true,
            precision: None,
            scale: None,
            time_unit: None,
            timezone: None,
        });
    }
    for field in fields {
        source.fields.insert(field.name.clone(), field);
    }
    let filter = if before.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", before.join(" AND "))
    };
    Ok(format!(
        "(SELECT *,{} FROM {table}{filter})",
        columns.join(",")
    ))
}

pub(crate) fn needs_snapshot(q: &QuerySpec, model: &SemanticModel) -> bool {
    struct Search<'a> {
        model: &'a SemanticModel,
        owner: &'a str,
        filtered: bool,
        seen: BTreeSet<(bool, &'a str, &'a str)>,
    }
    impl<'a> Search<'a> {
        fn finds(&mut self, e: &'a Expression, in_aggregate: bool) -> bool {
            if e.kind == "lod" && e.name != "include" {
                let is_fixed = e.name == "fixed";
                if in_aggregate || (is_fixed && self.filtered) {
                    return true;
                }
            }
            let owner = if e.entity.is_empty() {
                self.owner
            } else {
                &e.entity
            };
            let known = match e.kind.as_str() {
                "measure_ref" => {
                    let metric = self.model.metrics.iter().find(|m| m.name == e.name);
                    metric.map(|metric| &metric.expression)
                }
                "field_ref" => self
                    .model
                    .field(owner, &e.name)
                    .and_then(|field| field.expression.as_ref()),
                _ => None,
            };
            if let Some(known) = known
                && self.seen.insert((in_aggregate, &e.kind, &e.name))
                && self.finds(known, in_aggregate)
            {
                return true;
            }
            let in_aggregate = in_aggregate || e.kind == "agg";
            e.children
                .iter()
                .any(|child| self.finds(child, in_aggregate))
        }
    }
    let mut search = Search {
        model,
        owner: &q.from_datasource,
        filtered: !q.filters.is_empty(),
        seen: BTreeSet::new(),
    };
    q.select
        .iter()
        .map(|item| &item.expression)
        .chain(&q.group_by)
        .chain(q.filters.iter().map(|filter| &filter.expression))
        .any(|e| search.finds(e, false))
}
