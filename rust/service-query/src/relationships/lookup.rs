use super::{Plan, Step};
use crate::{
    Cell, Dataset, Expression, QuerySpec, Scalar, SelectItem, SemanticModel,
    errors::*,
    executor,
    rls::{self, Access},
};
use dataviz_dataset_snapshot::ParsedTimestamp;
use dataviz_query_runtime::{
    protocol::RuntimeLimits,
    scalar::{CanonicalKey, DateTimeKind, parse_wire_date},
};
use dataviz_service_core::ServiceResult;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    mem::{Discriminant, discriminant},
    sync::Arc,
    time::Instant,
};

#[derive(Clone, Eq, PartialEq, Hash)]
enum Part {
    Value(Discriminant<Scalar>, CanonicalKey),
    Timestamp(chrono::NaiveDateTime, bool),
}
type Key = Vec<Part>;

fn invalid_date() -> dataviz_service_core::ServiceError {
    material("Date-part relationship key is not a naive date or timestamp.")
}
fn part(value: &Cell, date: bool) -> ServiceResult<Option<Part>> {
    if matches!(value, Cell::Scalar(Scalar::Null)) {
        return Ok(None);
    }
    if date {
        let day = match value {
            Cell::Scalar(Scalar::Date(day)) => *day,
            Cell::Scalar(Scalar::DateTime(DateTimeKind::Naive(dt))) => dt.date(),
            Cell::Scalar(Scalar::String(s)) | Cell::Timestamp(s) if s.is_ascii() => {
                if s.len() == 10 {
                    parse_wire_date(s).ok_or_else(invalid_date)?
                } else {
                    let ts = ParsedTimestamp::parse(s, true).map_err(|_| invalid_date())?;
                    if ts.aware || s.as_bytes().get(10) != Some(&b'T') {
                        return Err(invalid_date());
                    }
                    ts.utc_naive.date()
                }
            }
            _ => return Err(invalid_date()),
        };
        return Ok(Some(Part::Value(
            discriminant(&Scalar::Date(day)),
            CanonicalKey::Date(day),
        )));
    }
    Ok(Some(match value {
        Cell::Timestamp(s) if s.is_ascii() => {
            let ts = ParsedTimestamp::parse(s, true).map_err(|_| invalid_date())?;
            Part::Timestamp(ts.utc_naive, ts.aware)
        }
        Cell::Scalar(Scalar::Float(f)) if !f.is_finite() => return Err(invalid()),
        Cell::Scalar(Scalar::Decimal(d))
            if d.exp.unsigned_abs()
                > dataviz_query_runtime::scalar::MAX_DECIMAL_EXPONENT as u32 =>
        {
            return Err(invalid());
        }
        Cell::Scalar(Scalar::List(_) | Scalar::Tuple(_)) | Cell::Timestamp(_) => {
            return Err(invalid());
        }
        Cell::Scalar(s @ (Scalar::Int(_) | Scalar::Float(_) | Scalar::Decimal(_))) => {
            Part::Value(discriminant(&Scalar::Float(0.0)), s.canonical_key())
        }
        Cell::Scalar(s) => Part::Value(discriminant(s), s.canonical_key()),
    }))
}
fn column(data: &Dataset, name: &str) -> ServiceResult<usize> {
    data.columns
        .iter()
        .position(|v| v == name)
        .ok_or_else(|| material("Relationship physical source_column is missing."))
}
fn keys(
    step: &Step,
    child: bool,
    as_text: bool,
    data: &Dataset,
    model: &SemanticModel,
    end: Instant,
) -> ServiceResult<Vec<Option<Key>>> {
    let (fields, unique) = if child {
        (&step.child_keys, step.child_unique)
    } else {
        (&step.parent_keys, step.parent_unique)
    };
    let indices = fields
        .iter()
        .map(|name| {
            let field = model
                .field(&data.name, name)
                .filter(|f| f.expression.is_none())
                .ok_or_else(unsupported)?;
            column(data, field.physical())
        })
        .collect::<ServiceResult<Vec<_>>>()?;
    let mut seen = HashSet::new();
    let mut results = Vec::new();
    for row in &data.rows {
        check(end)?;
        let mut key = Vec::new();
        for &i in &indices {
            let cell = row.get(i).ok_or_else(invalid)?;
            if as_text && let Cell::Scalar(Scalar::Int(n)) = cell {
                let value = Scalar::String(n.to_string());
                key.push(Part::Value(discriminant(&value), value.canonical_key()));
            } else if let Some(p) = part(cell, step.date_part)? {
                key.push(p)
            }
        }
        if key.len() != indices.len() {
            if unique && step.date_part {
                return Err(material(
                    "Date-part relationship one-side keys must not be blank.",
                ));
            }
            results.push(None)
        } else {
            if unique && !seen.insert(key.clone()) {
                return Err(material(if child {
                    "Duplicate lookup key would cause aggregate fanout."
                } else if step.child_unique {
                    "Duplicate fact key violates one-to-one relationship."
                } else {
                    "Duplicate key violates one-side relationship uniqueness."
                }));
            }
            results.push(Some(key))
        }
    }
    Ok(results)
}
fn semi_filter(
    plan: &mut Plan,
    owner: usize,
    data: &Dataset,
    surviving: &mut Vec<usize>,
    access: &Access<'_>,
    end: Instant,
) -> ServiceResult<()> {
    let mut fields = BTreeMap::new();
    let mut filters = Vec::new();
    for filter in std::mem::take(&mut plan.query.filters) {
        if !filter
            .expression
            .fields()
            .iter()
            .any(|a| plan.owner(a) == Some(owner))
        {
            plan.query.filters.push(filter);
            continue;
        }
        if filter.expression.kind != "field_ref" {
            return Err(unsupported());
        }
        let alias = &filter.expression.name;
        let ((_, name), _) = plan
            .aliases
            .iter()
            .find(|(_, a)| *a == alias)
            .ok_or_else(unsupported)?;
        fields.insert(alias.clone(), column(data, name)?);
        filters.push(filter);
    }
    if filters.is_empty() {
        return Ok(());
    }
    let id = "__snapshot_id";
    let mut input = Dataset {
        name: data.name.clone(),
        columns: fields.keys().cloned().collect(),
        rows: Vec::new(),
        window: None,
    };
    input.columns.push(id.into());
    for &i in surviving.iter() {
        check(end)?;
        let mut row = fields
            .values()
            .map(|&j| data.rows[i][j].clone())
            .collect::<Vec<_>>();
        row.push(Cell::Scalar(Scalar::Int(i.into())));
        input.rows.push(row)
    }
    let query = QuerySpec {
        from_datasource: data.name.clone(),
        select: vec![SelectItem {
            expression: Expression::field(id),
            alias: id.into(),
        }],
        filters,
        parameters: plan.query.parameters.clone(),
        ..Default::default()
    };
    let selected = executor::execute(
        &query,
        &SemanticModel::default(),
        &input,
        access,
        data.rows.len(),
        end,
    )?;
    let mut keep = Vec::new();
    for row in selected.rows {
        let [Cell::Scalar(Scalar::Int(index))] = row.as_slice() else {
            return Err(invalid());
        };
        let i = usize::try_from(index).map_err(|_| invalid())?;
        if surviving.binary_search(&i).is_err() {
            return Err(invalid());
        }
        keep.push(i)
    }
    *surviving = keep;
    Ok(())
}

pub(crate) fn execute(
    mut plan: Plan,
    model: &SemanticModel,
    datasets: &BTreeMap<String, Arc<Dataset>>,
    access: &Access<'_>,
    cap: usize,
    end: Instant,
) -> ServiceResult<Dataset> {
    if plan.context || !plan.parts.is_empty() || !plan.detached.is_empty() {
        return Err(unsupported());
    }
    let limits = RuntimeLimits::default();
    let mut cells = 0usize;
    let mut data = Vec::new();
    let mut visible = Vec::new();
    for owner in &plan.owners {
        let d = datasets
            .get(owner)
            .ok_or_else(|| material("Relationship datasource is not materialized"))?;
        if &d.name != owner {
            return Err(insecure());
        }
        cells = cells.saturating_add(d.rows.len().saturating_mul(d.columns.len()));
        if cells > limits.max_cells
            || d.rows.len() > limits.max_rows
            || d.columns.len() > limits.max_columns
        {
            return Err(input("Relationship inputs exceed the query input budget."));
        }
        let allow = rls::filter(model, d, access)?;
        let mut indices = Vec::new();
        for (i, row) in d.rows.iter().enumerate() {
            check(end)?;
            if row.len() != d.columns.len() {
                return Err(invalid());
            }
            if allow(row)? {
                indices.push(i)
            }
        }
        visible.push(indices);
        data.push(d);
    }
    let mut links = Vec::new();
    let mut semi = HashSet::new();
    for step in plan.steps.clone() {
        let p = step.parent;
        let c = step.child;
        let kind = |i: usize, key: &str| {
            model
                .field(&data[i].name, key)
                .map_or("", |f| f.data_type.as_str())
        };
        let integer =
            step.integer_owner(kind(p, &step.parent_keys[0]), kind(c, &step.child_keys[0]));
        let left = keys(&step, false, integer == Some(p), data[p], model, end)?;
        let right = keys(&step, true, integer == Some(c), data[c], model, end)?;
        if step.semi {
            semi.insert(c);
            semi_filter(&mut plan, c, data[c], &mut visible[c], access, end)?;
        } else if !step.child_unique {
            return Err(unsupported());
        }
        links.push((step, left, right, HashMap::new()));
    }
    for (step, left, right, index) in links.iter_mut().rev() {
        for &i in &visible[step.child] {
            check(end)?;
            if let Some(key) = &right[i] {
                index.insert(key.clone(), i);
            }
        }
        if step.required {
            visible[step.parent]
                .retain(|&i| left[i].as_ref().is_some_and(|k| index.contains_key(k)));
        }
    }
    let mut columns = Vec::new();
    let mut project = Vec::new();
    for ((owner, field), alias) in &plan.aliases {
        let i = plan
            .owners
            .iter()
            .position(|v| v == owner)
            .ok_or_else(invalid)?;
        if !semi.contains(&i) {
            columns.push(alias.clone());
            project.push((i, column(data[i], field)?))
        }
    }
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    let null = Cell::Scalar(Scalar::Null);
    for &i in &visible[0] {
        check(end)?;
        let mut indices = vec![None; data.len()];
        indices[0] = Some(i);
        for (step, left, _, index) in &links {
            if !step.semi {
                indices[step.child] = indices[step.parent]
                    .and_then(|j| left[j].as_ref())
                    .and_then(|k| index.get(k).copied());
            }
        }
        let mut row = Vec::new();
        for &(owner, col) in &project {
            let value = indices[owner].map_or(&null, |j| &data[owner].rows[j][col]);
            bytes = bytes.saturating_add(match value {
                Cell::Scalar(s) => s.memory_bytes(),
                Cell::Timestamp(s) => s.len(),
            });
            if bytes > limits.max_memory_bytes {
                return Err(input("Relationship inputs exceed the query memory budget."));
            }
            row.push(value.clone())
        }
        rows.push(row)
    }
    let joined = Dataset {
        name: plan.query.from_datasource.clone(),
        columns,
        rows,
        window: None,
    };
    executor::execute(
        &plan.query,
        &SemanticModel::default(),
        &joined,
        access,
        cap,
        end,
    )
}
