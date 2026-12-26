use crate::{
    Expression, QuerySpec, digest,
    errors::*,
    relationships::{Plan, Source},
    sql::{Bindings, Sql, ident},
};
use dataviz_dataset_snapshot::{PhysicalField, PhysicalType};
use dataviz_service_core::ServiceResult;
use std::collections::BTreeMap;

const WORTH_NODES: usize = 24;
const MAX_KEYS: usize = 8;

struct Column {
    expression: Expression,
    field: PhysicalField,
}

pub(crate) struct Map {
    pub name: String,
    pub statement: String,
    pub params: Bindings,
}

#[derive(Default)]
pub(crate) struct Mapped {
    columns: Vec<Column>,
}

fn row_level(e: &Expression) -> bool {
    let mut found = true;
    e.walk(&mut |e| {
        found &= matches!(
            e.kind.as_str(),
            "field_ref" | "literal" | "parameter_ref" | "conditional" | "binary" | "unary" | "func"
        )
    });
    found
}

fn nodes(e: &Expression) -> usize {
    1 + e.children.iter().map(nodes).sum::<usize>()
}

fn text_field(name: String) -> PhysicalField {
    PhysicalField {
        name,
        physical_type: PhysicalType::String,
        nullable: true,
        precision: None,
        scale: None,
        time_unit: None,
        timezone: None,
    }
}

fn is_text_step(e: &Expression) -> bool {
    e.kind == "func"
        && matches!(
            e.name.as_str(),
            "lower" | "upper" | "trim" | "substring" | "split" | "to_string" | "regexp_replace"
        )
        && !e.fields().is_empty()
}

fn shared_texts(e: &Expression) -> Vec<Expression> {
    fn collect<'a>(e: &'a Expression, found: &mut Vec<(&'a Expression, usize)>) {
        if is_text_step(e) {
            match found.iter_mut().find(|(known, _)| *known == e) {
                Some((_, times)) => *times += 1,
                None => found.push((e, 1)),
            }
            return;
        }
        for child in &e.children {
            collect(child, found);
        }
    }
    let mut found = Vec::new();
    collect(e, &mut found);
    found
        .into_iter()
        .filter(|(_, times)| *times > 1)
        .map(|(e, _)| e.clone())
        .collect()
}

fn replace_texts(e: &mut Expression, parts: &[Expression]) {
    if let Some(n) = parts.iter().position(|part| part == e) {
        *e = Expression::field(&format!("__text_{n}"));
        return;
    }
    for child in &mut e.children {
        replace_texts(child, parts);
    }
}

impl Mapped {
    fn visit(&mut self, e: &mut Expression, sql: &Sql<'_>) {
        if e.children.is_empty() {
            return;
        }
        if nodes(e) < WORTH_NODES {
            return;
        }
        if row_level(e)
            && (1..=MAX_KEYS).contains(&e.fields().len())
            && let Some(kind) = sql.kind(e)
            && !matches!(kind, PhysicalType::Decimal | PhysicalType::Timestamp)
        {
            let known = self.columns.iter().position(|c| &c.expression == e);
            let index = known.unwrap_or(self.columns.len());
            let name = format!("__mapped_{index}");
            let expression = std::mem::replace(e, Expression::field(&name));
            if known.is_none() {
                self.columns.push(Column {
                    expression,
                    field: PhysicalField {
                        physical_type: kind,
                        ..text_field(name)
                    },
                });
            }
            return;
        }
        for child in &mut e.children {
            self.visit(child, sql);
        }
    }

    pub fn rewrite(
        plan: &Plan,
        source: &mut Source,
        params: &mut Bindings,
    ) -> ServiceResult<Option<(QuerySpec, String)>> {
        let q = &plan.query;
        let mut query = q.clone();
        let mut mapped = Self::default();
        let sql = Sql {
            params: &mut *params,
            fields: &source.fields,
            query: q,
        };
        for e in query
            .select
            .iter_mut()
            .map(|s| &mut s.expression)
            .chain(&mut query.group_by)
            .chain(query.filters.iter_mut().map(|p| &mut p.expression))
        {
            mapped.visit(e, &sql);
        }
        if mapped.columns.is_empty() {
            return Ok(None);
        }
        let mut joins = String::new();
        let mut projections = String::new();
        for (i, column) in mapped.columns.iter().enumerate() {
            let mut keys = Vec::new();
            for alias in column.expression.fields() {
                let (owner, name) = plan
                    .aliases
                    .iter()
                    .find(|(_, known)| **known == alias)
                    .map(|(key, _)| key)
                    .ok_or_else(unsupported)?;
                let owner = plan
                    .owners
                    .iter()
                    .position(|known| known == owner)
                    .ok_or_else(unsupported)?;
                keys.push((owner, name.clone(), alias));
            }
            keys.sort();
            let owner = keys[0].0;
            let alone = keys.iter().all(|key| key.0 == owner);
            let mut selected = Vec::new();
            let mut same = Vec::new();
            let mut fields = BTreeMap::new();
            for (n, (_, name, alias)) in keys.iter().enumerate() {
                let key = format!("__key_{n}");
                selected.push(format!(
                    "{} AS {key}",
                    ident(if alone { name } else { alias })?
                ));
                same.push(format!(
                    "__rows.{} IS NOT DISTINCT FROM __map_{i}.{key}",
                    ident(alias)?
                ));
                let mut field = source.fields.get(alias).ok_or_else(unsupported)?.clone();
                field.name = key.clone();
                fields.insert(key, field);
            }
            let rows = if alone {
                format!("snapshot_rows_{owner}")
            } else {
                "__secured".into()
            };
            let rows = format!("(SELECT DISTINCT {} FROM {rows})", selected.join(","));
            let mut expression = column.expression.clone();
            rename(&mut expression, &keys);
            let name = ident(&column.field.name)?;
            projections += &format!(",__map_{i}.__value AS {name}");
            let same = same.join(" AND ");
            let table = if alone {
                let mut own = Bindings::default();
                let statement = table(expression, rows, fields, &mut own, q)?;
                let hash = digest(format!("{statement}{:?}", own.0).as_bytes());
                let name = format!("__map_{hash}");
                if !source.maps.iter().any(|map| map.name == name) {
                    source.maps.push(Map {
                        name: name.clone(),
                        statement,
                        params: own,
                    });
                }
                name
            } else {
                format!("({})", table(expression, rows, fields, params, q)?)
            };
            joins += &format!(" LEFT JOIN {table} AS __map_{i} ON {same}");
        }
        source.ctes.push(format!(
            "__mapped AS (SELECT __rows.*{projections} FROM __secured AS __rows{joins})"
        ));
        for column in mapped.columns {
            if source
                .fields
                .insert(column.field.name.clone(), column.field)
                .is_some()
            {
                return Err(unsupported());
            }
        }
        Ok(Some((query, "__mapped".into())))
    }
}

fn rename(e: &mut Expression, keys: &[(usize, String, String)]) {
    if e.kind == "field_ref"
        && let Some(n) = keys.iter().position(|(_, _, alias)| *alias == e.name)
    {
        e.name = format!("__key_{n}");
    }
    for child in &mut e.children {
        rename(child, keys);
    }
}

fn table(
    mut expression: Expression,
    mut rows: String,
    mut fields: BTreeMap<String, PhysicalField>,
    params: &mut Bindings,
    query: &QuerySpec,
) -> ServiceResult<String> {
    let parts = shared_texts(&expression);
    if !parts.is_empty() {
        let mut texts = Vec::new();
        for (n, part) in parts.iter().enumerate() {
            let mut sql = Sql {
                params: &mut *params,
                fields: &fields,
                query,
            };
            texts.push(format!(",{} AS __text_{n}", sql.expr(part)?));
        }
        rows = format!("(SELECT *{} FROM {rows})", texts.concat());
        replace_texts(&mut expression, &parts);
        for n in 0..parts.len() {
            let name = format!("__text_{n}");
            fields.insert(name.clone(), text_field(name));
        }
    }
    let keys = fields
        .keys()
        .filter(|name| name.starts_with("__key_"))
        .cloned()
        .collect::<Vec<_>>()
        .join(",");
    let value = Sql {
        params,
        fields: &fields,
        query,
    }
    .expr(&expression)?;
    Ok(format!("SELECT {keys},{value} AS __value FROM {rows}"))
}
