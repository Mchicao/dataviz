use crate::{
    Cell, Dataset, Expression, QuerySpec, SemanticModel,
    dataset::scalar,
    errors::*,
    rls::{self, Access},
};
use dataviz_query_runtime::{
    engine::execute_request,
    protocol::*,
    scalar::{Scalar, cmp_scalars},
};
use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::Value;
use std::{cmp::Ordering, collections::HashMap, time::Instant};
fn node(e: &Expression) -> ServiceResult<ExprNode> {
    let mut result = ExprNode {
        kind: e.kind.clone(),
        value: None,
        lookup_entries: None,
        set_values: None,
        name: e.name.clone(),
        entity: e.entity.clone(),
        op: e.op.clone(),
        distinct: e.distinct,
        children: e.children.iter().map(node).collect::<ServiceResult<_>>()?,
    };
    match e.kind.as_str() {
        "literal" => result.value = Some(scalar(&e.value)?),
        "lookup_map" => {
            result.lookup_entries = Some(
                e.value
                    .as_object()
                    .ok_or_else(unsupported)?
                    .iter()
                    .map(|(k, v)| Ok((Scalar::String(k.clone()), scalar(v)?)))
                    .collect::<ServiceResult<_>>()?,
            )
        }
        "set_membership" => {
            result.set_values = Some(
                e.value
                    .as_array()
                    .ok_or_else(unsupported)?
                    .iter()
                    .map(scalar)
                    .collect::<ServiceResult<_>>()?,
            )
        }
        "opaque" => {
            return Err(ServiceError::new(
                "Opaque DAX execution is unavailable.",
                409,
                "OPAQUE_DAX_EXECUTION_UNAVAILABLE",
            ));
        }
        "principal" => return Err(insecure()),
        "binary" if e.data_type == "string" && matches!(e.op.as_str(), "eq" | "ne") => {
            result.children = std::mem::take(&mut result.children)
                .into_iter()
                .map(|child| ExprNode {
                    kind: "func".into(),
                    value: None,
                    lookup_entries: None,
                    set_values: None,
                    name: "lower".into(),
                    entity: String::new(),
                    op: String::new(),
                    distinct: false,
                    children: vec![child],
                })
                .collect();
        }
        _ => (),
    }
    Ok(result)
}
fn parameter(v: &Value) -> ServiceResult<Scalar> {
    if let Some(items) = v.as_array() {
        Ok(Scalar::List(
            items.iter().map(scalar).collect::<ServiceResult<_>>()?,
        ))
    } else {
        scalar(v)
    }
}
pub(crate) fn affordable(manifest: &crate::DatasetManifest) -> ServiceResult<()> {
    let limits = RuntimeLimits::default();
    let (rows, columns) = (manifest.total_rows, manifest.schema.len());
    if rows > limits.max_rows
        || columns > limits.max_columns
        || rows.saturating_mul(columns) > limits.max_cells
    {
        return Err(input("Dataset exceeds the query input budget."));
    }
    Ok(())
}
fn sort_blanks_as_zero(
    q: &QuerySpec,
    columns: &[String],
    rows: &mut [Vec<Scalar>],
) -> ServiceResult<()> {
    let mut keys = Vec::new();
    for key in &q.sort_by {
        let index = q
            .select
            .iter()
            .position(|item| item.expression == key.expression)
            .or_else(|| columns.iter().position(|name| *name == key.expression.name));
        let Some(index) = index else {
            if rows.is_empty() {
                continue;
            }
            return Err(unsupported());
        };
        let is_number = rows
            .iter()
            .map(|row| &row[index])
            .find(|value| !value.is_null())
            .is_some_and(|value| {
                matches!(
                    value,
                    Scalar::Int(_) | Scalar::Float(_) | Scalar::Decimal(_)
                )
            });
        keys.push((index, is_number, key.direction == "desc"));
    }
    let zero = Scalar::Int(0.into());
    let mut is_comparable = true;
    rows.sort_by(|left, right| {
        for &(index, is_number, is_desc) in &keys {
            let (a, b) = (&left[index], &right[index]);
            let presence = (!a.is_null()).cmp(&!b.is_null());
            let mut compare = |a: &Scalar, b: &Scalar| {
                cmp_scalars(a, b).unwrap_or_else(|_| {
                    is_comparable = false;
                    Ordering::Equal
                })
            };
            let found = if is_number {
                let left = if a.is_null() { &zero } else { a };
                let right = if b.is_null() { &zero } else { b };
                compare(left, right).then(presence)
            } else if a.is_null() || b.is_null() {
                presence
            } else {
                compare(a, b)
            };
            if found != Ordering::Equal {
                return if is_desc { found.reverse() } else { found };
            }
        }
        Ordering::Equal
    });
    if is_comparable {
        Ok(())
    } else {
        Err(unsupported())
    }
}
pub(crate) fn execute(
    q: &QuerySpec,
    model: &SemanticModel,
    data: &Dataset,
    access: &Access<'_>,
    cap: usize,
    end: Instant,
) -> ServiceResult<Dataset> {
    check(end)?;
    q.validate()?;
    if !q.facts.is_empty() || crate::fixed::needs_snapshot(q, model) {
        return Err(unsupported());
    }
    if !model.rls_intents.is_empty()
        && (!model.relationships.is_empty() || data.name != q.from_datasource)
    {
        return Err(denied("RLS relationship propagation is unavailable."));
    }
    let allow = rls::filter(model, data, access)?;
    let mut limits = RuntimeLimits::default();
    if data.rows.len() > limits.max_rows
        || data.columns.len() > limits.max_columns
        || data.rows.len().saturating_mul(data.columns.len()) > limits.max_cells
        || q.select.len() > limits.max_columns
        || q.group_by.len() > limits.max_columns
    {
        return Err(input("Dataset exceeds the query input budget."));
    }
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    for (i, row) in data.rows.iter().enumerate() {
        if i % 1024 == 0 {
            check(end)?
        }
        if row.len() != data.columns.len() {
            return Err(material("Invalid persisted dataset."));
        }
        if !allow(row)? {
            continue;
        }
        let mut cells = Vec::with_capacity(row.len());
        for c in row {
            let Cell::Scalar(v) = c else {
                return Err(ServiceError::new(
                    "Timestamp scalars are unsupported by query-runtime.",
                    422,
                    "UNSUPPORTED_QUERY",
                ));
            };
            match v {
                Scalar::Float(f) if !f.is_finite() => return Err(crate::dataset::bad_scalar()),
                Scalar::Decimal(d)
                    if d.exp.unsigned_abs()
                        > dataviz_query_runtime::scalar::MAX_DECIMAL_EXPONENT as u32 =>
                {
                    return Err(crate::dataset::bad_scalar());
                }
                Scalar::List(_) | Scalar::Tuple(_) => return Err(crate::dataset::bad_scalar()),
                _ => (),
            }
            let size = v.memory_bytes();
            bytes = bytes.saturating_add(size);
            if size > limits.max_cell_bytes || bytes > limits.max_memory_bytes {
                return Err(input("Dataset exceeds the query input budget."));
            }
            cells.push(v.clone())
        }
        rows.push(cells);
    }
    let mut calculated_fields = HashMap::new();
    let mut metrics = HashMap::new();
    let mut parameters = HashMap::new();
    let owner = model
        .entity(&q.from_datasource)
        .or_else(|| model.entity(&data.name));
    let mut pending = q
        .select
        .iter()
        .map(|s| &s.expression)
        .chain(q.filters.iter().chain(&q.selections).map(|p| &p.expression))
        .chain(q.sort_by.iter().map(|s| &s.expression))
        .chain(&q.group_by)
        .collect::<Vec<_>>();
    let mut visited = 0;
    while let Some(e) = pending.pop() {
        visited += 1;
        if visited > limits.max_ast_nodes {
            return Err(input("Expression AST exceeds node budget."));
        }
        pending.extend(&e.children);
        match e.kind.as_str() {
            "measure_ref" if !metrics.contains_key(&e.name) => {
                let metric = model
                    .metrics
                    .iter()
                    .find(|m| m.name == e.name)
                    .ok_or_else(unsupported)?;
                metrics.insert(
                    e.name.clone(),
                    MetricDef {
                        expression: node(&metric.expression)?,
                        entity: metric.entity.clone(),
                    },
                );
                pending.push(&metric.expression)
            }
            "field_ref" if !calculated_fields.contains_key(&e.name) => {
                if let Some(expr) = owner
                    .and_then(|ent| ent.fields.iter().find(|f| f.name == e.name))
                    .and_then(|f| f.expression.as_ref())
                {
                    calculated_fields.insert(e.name.clone(), node(expr)?);
                    pending.push(expr)
                }
            }
            "parameter_ref" => {
                if let Some(v) = q.parameters.get(&e.name).or_else(|| {
                    model
                        .parameters
                        .iter()
                        .find(|p| p.name == e.name)
                        .map(|p| &p.default_value)
                }) {
                    parameters.insert(e.name.clone(), parameter(v)?);
                }
            }
            _ => (),
        }
    }
    let query = QueryPayload {
        from_datasource: q.from_datasource.clone(),
        select: q
            .select
            .iter()
            .map(|s| {
                Ok(SelectItemPayload {
                    expression: node(&s.expression)?,
                    alias: s.alias.clone(),
                })
            })
            .collect::<ServiceResult<_>>()?,
        filters: q
            .filters
            .iter()
            .chain(&q.selections)
            .map(|p| {
                Ok(PredicatePayload {
                    op: p.op.clone(),
                    expression: node(&p.expression)?,
                    values: p.values.iter().map(scalar).collect::<ServiceResult<_>>()?,
                })
            })
            .collect::<ServiceResult<_>>()?,
        group_by: q.group_by.iter().map(node).collect::<ServiceResult<_>>()?,
        sort_by: q
            .sort_by
            .iter()
            .filter(|_| !q.blanks_as_zero)
            .map(|s| {
                Ok(SortKeyPayload {
                    expression: node(&s.expression)?,
                    direction: if s.direction == "desc" {
                        SortDirection::Desc
                    } else {
                        SortDirection::Asc
                    },
                })
            })
            .collect::<ServiceResult<_>>()?,
        limit: None,
    };
    check(end)?;
    limits.timeout_ms = (end.saturating_duration_since(Instant::now()).as_millis() as u64)
        .clamp(1, limits.timeout_ms);
    let req = ExecuteRequest {
        dataset_name: data.name.clone(),
        columns: data.columns.clone(),
        rows,
        query,
        calculated_fields,
        metrics,
        parameters,
        limits,
    };
    let (columns, mut rows) = execute_request(&req).map_err(|e| match e.kind {
        ErrorKind::ResourceLimit if Instant::now() >= end => deadline(),
        ErrorKind::ResourceLimit => input("Query runtime resource limit exceeded."),
        ErrorKind::UnknownField => ServiceError::bad_request("Unknown query field."),
        _ => unsupported(),
    })?;
    check(end)?;
    let measures = q.omitted_when_blank();
    if !measures.is_empty() {
        rows.retain(|row| measures.iter().any(|&i| !row[i].is_null()));
    }
    if q.blanks_as_zero {
        sort_blanks_as_zero(q, &columns, &mut rows)?;
    }
    let rows = rows
        .into_iter()
        .skip(q.offset.unwrap_or(0))
        .take(cap.saturating_add(1))
        .map(|r| r.into_iter().map(Cell::Scalar).collect())
        .collect();
    Dataset {
        name: format!("{}__result", data.name),
        columns,
        rows,
        window: None,
    }
    .window(q.limit, q.offset, cap)
}
