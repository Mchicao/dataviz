use super::*;
use dataviz_pbip_dax::tokens::{Kind, Token, tokenize};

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
    for (field, text) in candidates(table).take(256) {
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

pub(super) fn needs_target(table: &SourceNode) -> bool {
    if candidates(table).next().is_some() {
        return true;
    }
    table
        .raw_payload
        .as_ref()
        .and_then(|p| p.get("columns"))
        .and_then(Value::as_array)
        .is_some_and(|fields| {
            fields.iter().any(|field| {
                field["type"] == "calculated"
                    && field["expression"]
                        .as_str()
                        .and_then(|text| parse(text, &table.name))
                        .is_some()
            })
        })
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
    if formulas.len() != step.bindings.len() || formulas.len() > 256 {
        return Err(unsupported());
    }
    let budget = || SourceUnavailable::new("hydration_budget");
    let original = formulas.len();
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
        let left = position(&decoded.columns, &casefold(source))?;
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
    }
    if formulas.len() != original && !formulas.is_empty() {
        step.worker =
            refresh_plan::column_worker(formulas.iter().filter_map(|f| f["expression"].as_str()));
    }
    Ok(())
}
