use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::*;
use dataviz_pbip_dax::tokens::{Kind, Token, tokenize};

const MAX_LOOKUP_FORMULAS: usize = 256;
const MAX_PARTITION_EXPRESSION_BYTES: usize = 65_536;

struct Reference {
    target: String,
    result: String,
    keys: Option<(String, String)>,
}

fn parse(text: &str, owner: &str) -> Option<Reference> {
    if text.len() > 4096 {
        return None;
    }
    let tokens = tokenize(text)?;
    let [function, open, args @ .., close] = tokens.as_slice() else {
        return None;
    };
    if !open.is(Kind::Symbol, "(") || !close.is(Kind::Symbol, ")") {
        return None;
    }
    let table = |t: &Token| matches!(t.kind, Kind::Table | Kind::Word);
    let [target, result, rest @ ..] = args else {
        return None;
    };
    if !table(target) || result.kind != Kind::Bracket || target.name == casefold(owner) {
        return None;
    }
    let keys = match rest {
        [] if function.is(Kind::Word, "related") => None,
        [a, other, key, b, search @ ..]
            if function.is(Kind::Word, "lookupvalue")
                && a.is(Kind::Symbol, ",")
                && b.is(Kind::Symbol, ",")
                && table(other)
                && other.name == target.name
                && key.kind == Kind::Bracket =>
        {
            let field = match search {
                [field] => field,
                [source, field] if table(source) && source.name == casefold(owner) => field,
                _ => return None,
            };
            if field.kind != Kind::Bracket {
                return None;
            }
            Some((field.name.clone(), key.name.clone()))
        }
        _ => return None,
    };
    Some(Reference {
        target: target.name.clone(),
        result: result.name.clone(),
        keys,
    })
}

fn candidates(table: &SourceNode) -> impl Iterator<Item = (&SourceNode, &str)> {
    table
        .children
        .iter()
        .filter(|field| field.origin_tag == "calculated_column")
        .filter_map(|field| {
            let text = field
                .attributes
                .get("expression")
                .or_else(|| field.raw_payload.as_ref()?.get("expression"))?
                .as_str()?;
            parse(text, &table.name)?;
            Some((field, text))
        })
}

pub(super) fn derive_available(
    table: &SourceNode,
    nodes: &[&SourceNode],
    datasets: &BTreeMap<String, BoundTable>,
    bound: &mut BoundTable,
    accounting: &mut Accounting,
) -> Result<(), SourceUnavailable> {
    if nodes.iter().any(|n| n.origin_tag == "security_role") {
        return Ok(());
    }
    for (field, text) in candidates(table).take(MAX_LOOKUP_FORMULAS) {
        let request = refresh_plan::ColumnsRequest {
            table: table.name.clone(),
            columns: bound.columns.clone(),
            today: None,
            fields: serde_json::json!([{"name":field.name,"type":"calculated","dataType":field.attributes.get("tmdl_data_type"),"expression":text}]),
        };
        let Ok(Some(mut step)) = refresh_plan::plan_columns(&request) else {
            continue;
        };
        let mut decoded = DecodedTable::new(
            std::mem::take(&mut bound.columns),
            std::mem::take(&mut bound.types),
            std::mem::take(&mut bound.rows),
        );
        let result = append(&mut step, &mut decoded, accounting, table, nodes, datasets);
        bound.columns = decoded.columns;
        bound.types = decoded.types;
        bound.rows = decoded.rows;
        if let Err(err) = result {
            if err.reason == "hydration_budget" {
                return Err(err);
            }
            for row in &mut bound.rows {
                row.truncate(bound.columns.len());
            }
        }
    }
    Ok(())
}

fn lookup_targets(table: &SourceNode) -> BTreeSet<String> {
    let mut targets = BTreeSet::new();
    for (_, text) in candidates(table).take(MAX_LOOKUP_FORMULAS) {
        if let Some(reference) = parse(text, &table.name) {
            targets.insert(reference.target);
        }
    }
    if let Some(fields) = table
        .raw_payload
        .as_ref()
        .and_then(|payload| payload.get("columns"))
        .and_then(Value::as_array)
    {
        for field in fields
            .iter()
            .filter(|field| field.get("type").and_then(Value::as_str) == Some("calculated"))
            .take(MAX_LOOKUP_FORMULAS)
        {
            if let Some(reference) = field
                .get("expression")
                .and_then(Value::as_str)
                .and_then(|text| parse(text, &table.name))
            {
                targets.insert(reference.target);
            }
        }
    }
    targets
}

fn partition_dependency(expression: &str) -> Option<String> {
    if expression.len() > MAX_PARTITION_EXPRESSION_BYTES {
        return None;
    }
    refresh_plan::partition_dependency(expression)
}

fn table_order(items: &[(&SourceNode, Vec<SourceNode>)]) -> Vec<usize> {
    let count = items.len();
    let is_calculated: Vec<bool> = items
        .iter()
        .map(|(_, parts)| {
            parts.iter().any(|part| {
                part.attributes.get("source_kind").and_then(Value::as_str) == Some("calculated")
            })
        })
        .collect();

    let mut by_casefold: BTreeMap<String, Option<usize>> = BTreeMap::new();
    let mut by_exact: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (idx, (table, parts)) in items.iter().enumerate() {
        let key = casefold(&table.name);
        by_casefold
            .entry(key)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(idx));
        if !parts.is_empty() {
            let exact = by_exact.entry(table.name.as_str()).or_default();
            if exact.len() < 2 {
                exact.push(idx);
            }
        }
    }

    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut in_degree: Vec<usize> = vec![0; count];
    for (idx, (table, parts)) in items.iter().enumerate() {
        if parts.is_empty() {
            continue;
        }
        let mut deps = BTreeSet::new();
        for target in lookup_targets(table) {
            if let Some(Some(dep)) = by_casefold.get(&target)
                && *dep != idx
                && !items[*dep].1.is_empty()
            {
                deps.insert(*dep);
            }
        }
        if parts.len() == 1
            && parts[0]
                .attributes
                .get("source_kind")
                .and_then(Value::as_str)
                == Some("calculated")
            && let Ok(expr) = partition_expression(table, &parts[0], true)
            && let Some(source) = partition_dependency(&expr)
            && let Some(matches) = by_exact.get(source.as_str())
        {
            for &dep in matches {
                if dep != idx {
                    deps.insert(dep);
                }
            }
        }
        for dep in deps {
            dependents[dep].push(idx);
            in_degree[idx] += 1;
        }
    }

    let mut ready: BinaryHeap<Reverse<(bool, usize)>> = BinaryHeap::new();
    for (idx, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            ready.push(Reverse((is_calculated[idx], idx)));
        }
    }

    let mut order = Vec::with_capacity(count);
    let mut placed = vec![false; count];
    while let Some(Reverse((_, idx))) = ready.pop() {
        placed[idx] = true;
        order.push(idx);
        for &next in &dependents[idx] {
            in_degree[next] -= 1;
            if in_degree[next] == 0 {
                ready.push(Reverse((is_calculated[next], next)));
            }
        }
    }

    if order.len() < count {
        let mut remaining: Vec<usize> = placed
            .iter()
            .enumerate()
            .filter_map(|(idx, &done)| (!done).then_some(idx))
            .collect();
        remaining.sort_by_key(|&idx| (is_calculated[idx], idx));
        order.extend(remaining);
    }

    order
}

pub(super) fn order_tables(items: &mut Vec<(&SourceNode, Vec<SourceNode>)>) {
    if items.len() <= 1 {
        return;
    }
    let order = table_order(items);
    let mut slots: Vec<Option<(&SourceNode, Vec<SourceNode>)>> =
        items.drain(..).map(Some).collect();
    for idx in order {
        if let Some(item) = slots[idx].take() {
            items.push(item);
        }
    }
}

fn unsupported() -> SourceUnavailable {
    SourceUnavailable::new("calculation_relationship_unsupported")
}

fn unique<T>(mut items: impl Iterator<Item = T>) -> Result<T, SourceUnavailable> {
    let item = items.next().ok_or_else(unsupported)?;
    if items.next().is_some() {
        return Err(unsupported());
    }
    Ok(item)
}

fn position(names: &[String], key: &str) -> Result<usize, SourceUnavailable> {
    unique(
        names
            .iter()
            .enumerate()
            .filter_map(|(i, n)| (casefold(n) == key).then_some(i)),
    )
}

fn link_keys(
    nodes: &[&SourceNode],
    owner: &str,
    target: &str,
) -> Result<(String, String), SourceUnavailable> {
    let link = unique(nodes.iter().filter(|n| {
        n.origin_tag == "relationship"
            && n.attributes.get("is_active") == Some(&Value::Bool(true))
            && n.attributes.get("from_table").and_then(Value::as_str) == Some(owner)
            && n.attributes.get("to_table").and_then(Value::as_str) == Some(target)
    }))?;
    if !matches!(
        link.attributes.get("cardinality").and_then(Value::as_str),
        Some("many_to_one" | "one_to_one" | "")
    ) || link.attributes.contains_key("join_key_mode")
    {
        return Err(unsupported());
    }
    let key = |name: &str| {
        let [Value::String(key)] = link.attributes.get(name)?.as_array()?.as_slice() else {
            return None;
        };
        Some(casefold(key))
    };
    Ok((
        key("from_columns").ok_or_else(unsupported)?,
        key("to_columns").ok_or_else(unsupported)?,
    ))
}

pub(super) fn append(
    step: &mut refresh_plan::Step,
    decoded: &mut DecodedTable,
    accounting: &mut Accounting,
    owner: &SourceNode,
    nodes: &[&SourceNode],
    datasets: &BTreeMap<String, BoundTable>,
) -> Result<(), SourceUnavailable> {
    let formulas = step.request["calculated"]
        .as_array_mut()
        .ok_or_else(unsupported)?;
    if formulas.len() != step.bindings.len() || formulas.len() > MAX_LOOKUP_FORMULAS {
        return Err(unsupported());
    }
    let budget = || SourceUnavailable::new("hydration_budget");
    let original = formulas.len();
    loop {
        let mut progressed = false;
        let mut deferred: Option<SourceUnavailable> = None;
        for i in (0..formulas.len()).rev() {
            let Some(reference) = formulas[i]["expression"]
                .as_str()
                .and_then(|t| parse(t, &owner.name))
            else {
                continue;
            };
            if nodes.iter().any(|n| n.origin_tag == "security_role") {
                return Err(unsupported());
            }
            let target = unique(
                nodes
                    .iter()
                    .filter(|n| n.origin_tag == "table" && casefold(&n.name) == reference.target),
            )?;
            let data = datasets
                .get(&target.name)
                .ok_or_else(|| SourceUnavailable::new("calculation_dependency_missing"))?;
            let keys = link_keys(nodes, &owner.name, &target.name)?;
            for name in [&keys.1, &reference.result] {
                unique(target.children.iter().filter(|n| {
                    matches!(n.origin_tag.as_str(), "column" | "calculated_column")
                        && casefold(&n.name) == *name
                }))?;
            }
            if reference.keys.is_some_and(|given| given != keys) {
                return Err(unsupported());
            }
            let field = unique(
                owner
                    .children
                    .iter()
                    .filter(|n| n.origin_tag == "column" && casefold(&n.name) == keys.0),
            )?;
            let source = field
                .attributes
                .get("source_column")
                .and_then(Value::as_str)
                .ok_or_else(unsupported)?;
            let source_cf = casefold(source);
            let left = match position(&decoded.columns, &source_cf) {
                Ok(left) => left,
                Err(err) => {
                    let present = decoded.columns.iter().any(|col| casefold(col) == source_cf);
                    let pending_lookup = !present
                        && step.bindings.iter().enumerate().any(|(j, binding)| {
                            j != i
                                && casefold(&binding.key) == source_cf
                                && formulas[j]["expression"]
                                    .as_str()
                                    .and_then(|t| parse(t, &owner.name))
                                    .is_some()
                        });
                    if pending_lookup {
                        deferred = Some(err);
                        continue;
                    }
                    return Err(err);
                }
            };
            let right = position(&data.columns, &keys.1)?;
            let result = position(&data.columns, &reference.result)?;
            let binding = &step.bindings[i];
            if decoded.types[left] != "int64"
                || data.types[right] != "int64"
                || data.types[result] != binding.kind
            {
                return Err(unsupported());
            }
            if accounting.calls >= accounting.limits.max_decoder_calls
                || decoded.rows.len().saturating_mul(decoded.columns.len() + 1)
                    > accounting.limits.max_cells.saturating_sub(accounting.cells)
            {
                return Err(budget());
            }
            accounting.calls += 1;
            let mut index = BTreeMap::new();
            for row in &data.rows {
                if Instant::now() >= accounting.deadline {
                    return Err(budget());
                }
                let Scalar::Int(id) = row[right] else {
                    return Err(unsupported());
                };
                if index.insert(id, &row[result]).is_some() {
                    return Err(unsupported());
                }
            }
            for row in &mut decoded.rows {
                if Instant::now() >= accounting.deadline {
                    return Err(budget());
                }
                let value = match row[left] {
                    Scalar::Null => &Scalar::Null,
                    Scalar::Int(id) => index.get(&id).copied().unwrap_or(&Scalar::Null),
                    _ => return Err(unsupported()),
                };
                accounting.output_bytes = accounting
                    .output_bytes
                    .saturating_add(value.display_len_estimate() + 1);
                if accounting.output_bytes > accounting.limits.max_output_bytes {
                    return Err(budget());
                }
                row.push(value.clone());
            }
            decoded.columns.push(binding.key.clone());
            decoded.types.push(binding.kind.into());
            formulas.remove(i);
            step.bindings.remove(i);
            progressed = true;
        }
        match deferred {
            None => break,
            Some(err) if !progressed => return Err(err),
            Some(_) => {}
        }
    }
    if formulas.len() != original && !formulas.is_empty() {
        step.worker =
            refresh_plan::column_worker(formulas.iter().filter_map(|f| f["expression"].as_str()));
    }
    Ok(())
}
