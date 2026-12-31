use crate::py::{Res, Tables, reject};
use serde_json::{Map, Value};
use std::collections::HashMap;

pub struct Node {
    pub kind: String,
    pub tag: String,
    pub name: String,
    pub id: String,
    pub page_id: String,
    pub width: f64,
    pub height: f64,
    pub visual_type: String,
    pub visual_id: String,
    pub format: Option<String>,
    pub sort_by: Option<String>,
    pub raw: Option<Value>,
    pub projections: Option<Value>,
    pub level_columns: Option<Vec<(String, Option<String>)>>,
    pub kids: Vec<usize>,
}

pub struct ExprNode {
    pub kind: String,
    pub name: String,
    pub entity: String,
    pub kids: Vec<usize>,
}

pub struct Field {
    pub name: String,
    pub expr: Option<usize>,
}

pub struct Entity {
    pub name: String,
    pub fields: Vec<Field>,
}

pub struct Metric {
    pub name: String,
    pub entity: String,
    pub format_string: String,
    pub expr: usize,
}

pub struct Model {
    pub name: String,
    pub schema_version: String,
    pub relationships: usize,
    pub lookups: Value,
    pub related_lookups: Value,
    pub spread_lookups: Value,
    pub bridged_lookups: Value,
    pub filter_reach: Value,
    pub unique_keys: Value,
    pub row_links: Value,
    pub entities: Vec<Entity>,
    pub metrics: Vec<Metric>,
    pub parameters: Vec<String>,
    pub arena: Vec<ExprNode>,
}

pub struct Source {
    pub origin: String,
    pub artifact_path: String,
    pub artifact_hash: String,
    pub schema_version: String,
}

pub struct Request {
    pub destination: String,
    pub origin: String,
    pub doc_name: String,
    pub source: Source,
    pub model: Model,
    pub semantic_notes: Vec<String>,
    pub nodes: Vec<Node>,
    pub variation_levels: Vec<(Vec<String>, String, String)>,
    pub tables: Tables,
}

fn take(map: &mut Map<String, Value>, key: &str) -> Res<Value> {
    match map.remove(key) {
        Some(value) => Ok(value),
        None => reject("request_missing_field"),
    }
}

fn into_object(value: Value) -> Res<Map<String, Value>> {
    match value {
        Value::Object(map) => Ok(map),
        _ => reject("request_shape"),
    }
}

fn into_array(value: Value) -> Res<Vec<Value>> {
    match value {
        Value::Array(items) => Ok(items),
        _ => reject("request_shape"),
    }
}

fn into_string(value: Value) -> Res<String> {
    match value {
        Value::String(text) => Ok(text),
        _ => reject("request_shape"),
    }
}

fn into_usize(value: &Value) -> Res<usize> {
    match value.as_u64().and_then(|n| usize::try_from(n).ok()) {
        Some(number) => Ok(number),
        None => reject("request_shape"),
    }
}

fn take_str(map: &mut Map<String, Value>, key: &str) -> Res<String> {
    into_string(take(map, key)?)
}

fn take_obj(map: &mut Map<String, Value>, key: &str) -> Res<Map<String, Value>> {
    into_object(take(map, key)?)
}

fn take_arr(map: &mut Map<String, Value>, key: &str) -> Res<Vec<Value>> {
    into_array(take(map, key)?)
}

fn index_list(value: Value, limit: usize, floor: usize) -> Res<Vec<usize>> {
    let mut out = Vec::new();
    for item in into_array(value)? {
        let index = into_usize(&item)?;
        if index >= limit || index <= floor {
            return reject("request_index");
        }
        out.push(index);
    }
    Ok(out)
}

fn char_table(map: Map<String, Value>) -> Res<HashMap<char, String>> {
    let mut out = HashMap::new();
    for (key, value) in map {
        let mut chars = key.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => {
                out.insert(c, into_string(value)?);
            }
            _ => return reject("request_shape"),
        }
    }
    Ok(out)
}

fn parse_model(mut map: Map<String, Value>) -> Res<Model> {
    let mut arena = Vec::new();
    for item in take_arr(&mut map, "nodes")? {
        let mut parts = into_array(item)?.into_iter();
        let (Some(kind), Some(name), Some(entity), Some(kids), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return reject("request_shape");
        };
        arena.push(ExprNode {
            kind: into_string(kind)?,
            name: into_string(name)?,
            entity: into_string(entity)?,
            kids: Vec::new(),
        });
        let position = arena.len() - 1;
        let kids = index_list(kids, usize::MAX, position)?;
        arena[position].kids = kids;
    }
    let total = arena.len();
    if arena
        .iter()
        .any(|node| node.kids.iter().any(|k| *k >= total))
    {
        return reject("request_index");
    }
    let optional_expr = |value: Value| -> Res<Option<usize>> {
        match value {
            Value::Null => Ok(None),
            other => {
                let index = into_usize(&other)?;
                if index < total {
                    Ok(Some(index))
                } else {
                    reject("request_index")
                }
            }
        }
    };
    let mut entities = Vec::new();
    for item in take_arr(&mut map, "entities")? {
        let mut entity = into_object(item)?;
        let name = take_str(&mut entity, "name")?;
        let mut fields = Vec::new();
        for field in take_arr(&mut entity, "fields")? {
            let mut field = into_object(field)?;
            fields.push(Field {
                name: take_str(&mut field, "name")?,
                expr: optional_expr(take(&mut field, "expr")?)?,
            });
        }
        entities.push(Entity { name, fields });
    }
    let mut metrics = Vec::new();
    for item in take_arr(&mut map, "metrics")? {
        let mut metric = into_object(item)?;
        let Some(expr) = optional_expr(take(&mut metric, "expr")?)? else {
            return reject("request_shape");
        };
        metrics.push(Metric {
            name: take_str(&mut metric, "name")?,
            entity: take_str(&mut metric, "entity")?,
            format_string: take_str(&mut metric, "format_string")?,
            expr,
        });
    }
    let mut parameters = Vec::new();
    for item in take_arr(&mut map, "parameters")? {
        parameters.push(into_string(item)?);
    }
    Ok(Model {
        name: take_str(&mut map, "name")?,
        schema_version: take_str(&mut map, "schema_version")?,
        relationships: into_usize(&take(&mut map, "relationships")?)?,
        lookups: map.remove("lookups").unwrap_or(Value::Null),
        related_lookups: map.remove("related_lookups").unwrap_or(Value::Null),
        spread_lookups: map.remove("spread_lookups").unwrap_or(Value::Null),
        bridged_lookups: map.remove("bridged_lookups").unwrap_or(Value::Null),
        filter_reach: map.remove("filter_reach").unwrap_or(Value::Null),
        unique_keys: map.remove("unique_keys").unwrap_or(Value::Null),
        row_links: map.remove("row_links").unwrap_or(Value::Null),
        entities,
        metrics,
        parameters,
        arena,
    })
}

fn parse_node(value: Value, index: usize, total: usize) -> Res<Node> {
    let mut map = into_object(value)?;
    let mut attrs = take_obj(&mut map, "a")?;
    let number = |attrs: &mut Map<String, Value>, key: &str| -> Res<f64> {
        match attrs.remove(key) {
            None | Some(Value::Null) => Ok(0.0),
            Some(Value::Number(n)) => match n.to_string().parse::<f64>() {
                Ok(parsed) if parsed.is_finite() => Ok(parsed),
                _ => reject("request_shape"),
            },
            Some(_) => reject("request_shape"),
        }
    };
    let optional_string = |attrs: &mut Map<String, Value>, key: &str| -> Res<String> {
        match attrs.remove(key) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(text)) => Ok(text),
            Some(_) => reject("request_shape"),
        }
    };
    let mut optional_text = |key: &str| -> Res<Option<String>> {
        match attrs.remove(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => reject("request_shape"),
        }
    };
    let format = optional_text("format")?;
    let sort_by = optional_text("sort_by")?;
    let width = number(&mut attrs, "width")?;
    let height = number(&mut attrs, "height")?;
    let page_id = optional_string(&mut attrs, "page_id")?;
    let visual_type = optional_string(&mut attrs, "visual_type")?;
    let visual_id = optional_string(&mut attrs, "visual_id")?;
    let projections = attrs.remove("projections").filter(|v| !v.is_null());
    let level_columns = match attrs.remove("level_columns") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut pairs = Vec::with_capacity(items.len());
            for item in items {
                let Value::Array(pair) = item else {
                    return reject("request_shape");
                };
                match <[Value; 2]>::try_from(pair) {
                    Ok([Value::String(level), Value::String(column)]) => {
                        pairs.push((level, Some(column)));
                    }
                    Ok([Value::String(level), Value::Null]) => pairs.push((level, None)),
                    _ => return reject("request_shape"),
                }
            }
            Some(pairs)
        }
        Some(_) => return reject("request_shape"),
    };
    let raw = match take(&mut map, "r")? {
        Value::Null => None,
        other => Some(other),
    };
    Ok(Node {
        kind: take_str(&mut map, "k")?,
        tag: take_str(&mut map, "t")?,
        name: take_str(&mut map, "n")?,
        id: take_str(&mut map, "i")?,
        page_id,
        width,
        height,
        visual_type,
        visual_id,
        format,
        sort_by,
        raw,
        projections,
        level_columns,
        kids: index_list(take(&mut map, "c")?, total, index)?,
    })
}

pub fn parse_request(value: Value, protocol: &str) -> Res<Request> {
    let mut map = into_object(value)?;
    if take_str(&mut map, "protocol")? != protocol {
        return reject("protocol_mismatch");
    }
    let mut source = take_obj(&mut map, "source")?;
    let source = Source {
        origin: take_str(&mut source, "origin")?,
        artifact_path: take_str(&mut source, "artifact_path")?,
        artifact_hash: take_str(&mut source, "artifact_hash")?,
        schema_version: take_str(&mut source, "source_ast_schema_version")?,
    };
    let raw_nodes = take_arr(&mut map, "nodes")?;
    let total = raw_nodes.len();
    let mut nodes = Vec::with_capacity(total);
    for (index, value) in raw_nodes.into_iter().enumerate() {
        nodes.push(parse_node(value, index, total)?);
    }
    if nodes.is_empty() {
        return reject("request_shape");
    }
    let mut semantic_notes = Vec::new();
    for note in take_arr(&mut map, "semantic_notes")? {
        semantic_notes.push(into_string(note)?);
    }
    let mut variation_levels = Vec::new();
    for item in take_arr(&mut map, "variation_levels")? {
        let Value::Array(parts) = item else {
            return reject("request_shape");
        };
        let mut parts = parts
            .into_iter()
            .map(into_string)
            .collect::<Res<Vec<String>>>()?;
        if parts.len() != 7 {
            return reject("request_shape");
        }
        let field = parts.pop().unwrap_or_default();
        let entity = parts.pop().unwrap_or_default();
        variation_levels.push((parts, entity, field));
    }
    let tables = Tables {
        fold: char_table(take_obj(&mut map, "fold")?)?,
        lower: char_table(take_obj(&mut map, "lower")?)?,
        escapes: char_table(take_obj(&mut map, "escapes")?)?,
    };
    Ok(Request {
        destination: take_str(&mut map, "destination")?,
        origin: take_str(&mut map, "origin")?,
        doc_name: take_str(&mut map, "doc_name")?,
        source,
        model: parse_model(take_obj(&mut map, "model")?)?,
        semantic_notes,
        nodes,
        variation_levels,
        tables,
    })
}
