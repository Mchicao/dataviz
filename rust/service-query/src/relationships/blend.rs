use super::lower;
use crate::{
    Expression, Predicate, QuerySpec, SemanticModel,
    errors::*,
    sql::{Bindings, Sql, ident},
};
use dataviz_dataset_snapshot::{PhysicalField, PhysicalType as T};
use dataviz_service_core::{ServiceError, ServiceResult};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const NAME: &str = "blend";
const COLUMN: &str = "__blend_";

pub(super) type Aliases = BTreeMap<(String, String), String>;

#[derive(Clone)]
pub(crate) struct Blend {
    pub entity: String,
    pub body: Expression,
    pub links: Vec<(Expression, Expression)>,
    pub filters: Vec<Predicate>,
}

pub(super) fn refused(reason: &str) -> ServiceError {
    ServiceError::new(reason, 422, "UNSUPPORTED_QUERY")
}

pub(super) fn is_blend(e: &Expression) -> bool {
    e.kind == "modify" && e.name == NAME
}

pub(super) fn is_column(e: &Expression) -> bool {
    e.kind == "field_ref" && e.entity.is_empty() && e.name.starts_with(COLUMN)
}

fn same(a: &Expression, b: &Expression) -> bool {
    (&a.kind, &a.name, &a.entity, &a.op, &a.value, a.distinct)
        == (&b.kind, &b.name, &b.entity, &b.op, &b.value, b.distinct)
        && a.children.len() == b.children.len()
        && a.children.iter().zip(&b.children).all(|(a, b)| same(a, b))
}

fn owned(e: &Expression, test: &impl Fn(&str) -> bool) -> bool {
    let mut fits = true;
    e.walk(&mut |e| fits &= e.kind != "field_ref" || test(&e.entity));
    fits
}

fn row_level(e: &Expression) -> bool {
    !matches!(e.kind.as_str(), "agg" | "lod" | "window" | "modify")
        && e.children.iter().all(row_level)
}

fn aggregated(e: &Expression) -> bool {
    match e.kind.as_str() {
        "agg" => e.children.iter().all(row_level),
        "field_ref" | "lod" | "window" | "modify" => false,
        _ => e.children.iter().all(aggregated),
    }
}

pub(super) fn detach(
    e: &mut Expression,
    model: &SemanticModel,
    keys: &[Expression],
    aliases: &mut Aliases,
    blends: &mut Vec<Blend>,
) -> ServiceResult<()> {
    if !is_blend(e) {
        for child in &mut e.children {
            detach(child, model, keys, aliases, blends)?;
        }
        return Ok(());
    }
    let entity = std::mem::take(&mut e.entity);
    let mut children = std::mem::take(&mut e.children).into_iter();
    let mut body = children.next().ok_or_else(unsupported)?;
    if model.entity(&entity).is_none() {
        return Err(unsupported());
    }
    if !aggregated(&body) || !owned(&body, &|owner: &str| owner == entity) {
        return Err(refused(
            "A blended value must be a plain aggregate of its own source.",
        ));
    }
    let mut links = Vec::new();
    for link in children {
        let ("binary", "eq", Ok([left, right])) = (
            link.kind.as_str(),
            link.op.as_str(),
            <[Expression; 2]>::try_from(link.children),
        ) else {
            return Err(unsupported());
        };
        if !row_level(&left)
            || !row_level(&right)
            || !owned(&left, &|owner: &str| owner != entity)
            || !owned(&right, &|owner: &str| owner == entity)
        {
            return Err(unsupported());
        }
        if keys.iter().any(|key| same(key, &left)) {
            links.push((left, right));
        }
    }
    lower(&mut body, aliases);
    for (left, right) in &mut links {
        lower(left, aliases);
        lower(right, aliases);
    }
    let index = blends
        .iter()
        .position(|known| known.entity == entity && known.body == body && known.links == links)
        .unwrap_or(blends.len());
    if index == blends.len() {
        blends.push(Blend {
            entity,
            body,
            links,
            filters: Vec::new(),
        });
    }
    *e = Expression {
        kind: "agg".into(),
        name: "max".into(),
        children: vec![Expression::field(&format!("{COLUMN}{index}"))],
        ..Default::default()
    };
    Ok(())
}

pub(super) fn claim_filters(
    filters: &mut Vec<Predicate>,
    aliases: &Aliases,
    blends: &mut [Blend],
) -> ServiceResult<()> {
    for filter in std::mem::take(filters) {
        let read = filter.expression.fields();
        let owners = aliases
            .iter()
            .filter(|(_, alias)| read.contains(*alias))
            .map(|((owner, _), _)| owner.as_str())
            .collect::<BTreeSet<_>>();
        if !owners
            .iter()
            .any(|owner| blends.iter().any(|blend| blend.entity == *owner))
        {
            filters.push(filter);
            continue;
        }
        let [owner] = owners.into_iter().collect::<Vec<_>>()[..] else {
            return Err(refused(
                "A filter cannot combine fields of blended sources.",
            ));
        };
        for blend in blends.iter_mut().filter(|blend| blend.entity == owner) {
            blend.filters.push(filter.clone());
        }
    }
    Ok(())
}

pub(super) fn direct_owners(
    query: &QuerySpec,
    having: &[Predicate],
    aliases: &Aliases,
) -> BTreeSet<String> {
    let read = query
        .select
        .iter()
        .map(|item| &item.expression)
        .chain(&query.group_by)
        .chain(query.filters.iter().chain(having).map(|p| &p.expression))
        .flat_map(Expression::fields)
        .collect::<BTreeSet<_>>();
    aliases
        .iter()
        .filter(|(_, alias)| read.contains(*alias))
        .map(|((owner, _), _)| owner.clone())
        .collect()
}

fn comparable(left: T, right: T) -> bool {
    left == right
        || matches!(
            (left, right),
            (T::Int64, T::Decimal) | (T::Decimal, T::Int64)
        )
}

pub(super) fn compile(
    blends: &[Blend],
    owners: &[String],
    columns: &[Vec<String>],
    fields: &mut BTreeMap<String, PhysicalField>,
    query: &QuerySpec,
    params: &mut Bindings,
) -> ServiceResult<Vec<String>> {
    let mut ctes = Vec::new();
    let mut values = String::new();
    let mut joins = String::new();
    for (n, blend) in blends.iter().enumerate() {
        let i = owners
            .iter()
            .position(|owner| *owner == blend.entity)
            .ok_or_else(insecure)?;
        let known = &*fields;
        let zoned = |e: &Expression| {
            e.fields().iter().any(|name| {
                known
                    .get(name)
                    .is_some_and(|field| field.timezone.is_some())
            })
        };
        let mut sql = Sql {
            fields: known,
            params: &mut *params,
            query,
        };
        let mut is_number = true;
        blend.body.walk(&mut |e| {
            is_number &= !matches!(e.name.as_str(), "min" | "max")
                || e.kind != "agg"
                || !e.children.first().is_some_and(|value| {
                    matches!(
                        sql.kind(value),
                        Some(T::Boolean | T::String | T::Date | T::Timestamp)
                    )
                });
        });
        if !is_number {
            return Err(refused("A blended value must be a number."));
        }
        let mut selected = columns[i].clone();
        selected.push(format!("t{i}.__snapshot_row AS __snapshot_row"));
        let mut rows = format!("(SELECT {} FROM secured_{i} t{i})", selected.join(","));
        let mut tests = Vec::new();
        for filter in &blend.filters {
            tests.push(format!("({})", sql.filter(filter)?));
        }
        if !tests.is_empty() {
            rows = format!("(SELECT * FROM {rows} WHERE {})", tests.join(" AND "));
        }
        let mut keys = Vec::new();
        let mut matches = Vec::new();
        for (k, (left, right)) in blend.links.iter().enumerate() {
            let typed = matches!(
                (sql.kind(left), sql.kind(right)),
                (Some(left), Some(right)) if comparable(left, right)
            );
            if !typed || zoned(left) != zoned(right) {
                return Err(refused(
                    "Blended sources must be linked by fields of the same type.",
                ));
            }
            rows = format!("(SELECT *,{} AS __link_{k} FROM {rows})", sql.expr(right)?);
            keys.push(format!("__link_{k}"));
            matches.push(format!("__blended_{n}.__link_{k} = {}", sql.expr(left)?));
        }
        let name = format!("{COLUMN}{n}");
        let mut projected = keys.clone();
        projected.push(format!("{} AS {}", sql.expr(&blend.body)?, ident(&name)?));
        let grouping = if keys.is_empty() {
            String::new()
        } else {
            format!(" GROUP BY {}", keys.join(","))
        };
        ctes.push(format!(
            "__blended_{n} AS (SELECT {} FROM {rows}{grouping})",
            projected.join(",")
        ));
        let on = if matches.is_empty() {
            "TRUE".into()
        } else {
            matches.join(" AND ")
        };
        values += &format!(",__blended_{n}.{}", ident(&name)?);
        joins += &format!(" LEFT JOIN __blended_{n} ON {on}");
        fields.insert(
            name.clone(),
            PhysicalField {
                name,
                physical_type: T::Float64,
                nullable: true,
                precision: None,
                scale: None,
                time_unit: None,
                timezone: None,
            },
        );
    }
    ctes.push(format!(
        "__secured AS (SELECT __rows.*{values} FROM __primary AS __rows{joins})"
    ));
    Ok(ctes)
}
