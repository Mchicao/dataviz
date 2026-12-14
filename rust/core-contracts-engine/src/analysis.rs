use crate::{BUDGET, MAX_NODES, MAX_RESPONSE_BYTES, Result, array, string};
use dataviz_pycompat::strip as trim;
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{Value, json};
use std::collections::HashMap;

fn first_descendant<'a, 'input>(
    node: Node<'a, 'input>,
    name: &str,
    work: &mut usize,
) -> Result<Option<Node<'a, 'input>>> {
    for child in node.descendants().skip(1) {
        if *work == 0 {
            return Err(BUDGET);
        }
        *work -= 1;
        if has_tag(child, name) {
            return Ok(Some(child));
        }
    }
    Ok(None)
}

fn has_tag(node: Node<'_, '_>, name: &str) -> bool {
    node.has_tag_name(name) && node.tag_name().namespace().is_none()
}

fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|attr| attr.name() == name && attr.namespace().is_none())
        .map(|attr| attr.value())
}

fn nonempty_attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    attr(node, name).filter(|value| !value.is_empty())
}

pub fn extract_connections(payload: &Value) -> Result<Value> {
    let xml = string(&payload["xml"])?;
    let options = ParsingOptions {
        allow_dtd: true,
        nodes_limit: MAX_NODES as u32,
        ..ParsingOptions::default()
    };
    let document = match Document::parse_with_options(xml, options) {
        Ok(document) => document,
        Err(roxmltree::Error::NodesLimitReached) => return Err(BUDGET),
        Err(_) => return Ok(Value::Null),
    };
    let mut result = Vec::new();
    let mut bytes = 0;
    let mut work = 4 * MAX_NODES;
    for ds in document.root_element().descendants().skip(1) {
        if !has_tag(ds, "datasource") {
            continue;
        }
        let internal = attr(ds, "name").unwrap_or_default();
        let name = nonempty_attr(ds, "caption").unwrap_or(internal);
        if name.is_empty() || name.contains("Parameters") {
            continue;
        }
        let (mut server, mut database, mut schema) = ("", "", "");
        let (mut kind, mut table, mut sql) = (Some("Unknown"), None, String::new());
        let table_name;
        if let Some(connection) = first_descendant(ds, "connection", &mut work)? {
            server = nonempty_attr(connection, "server")
                .or_else(|| attr(connection, "host"))
                .unwrap_or_default();
            database = nonempty_attr(connection, "dbname")
                .or_else(|| attr(connection, "database"))
                .unwrap_or_default();
            schema = attr(connection, "schema").unwrap_or_default();
            if let Some(relation) = first_descendant(connection, "relation", &mut work)? {
                kind = attr(relation, "type");
                if kind == Some("text") {
                    table = Some("CUSTOM SQL");
                    sql = relation
                        .children()
                        .take_while(|node| !node.is_element())
                        .filter(|node| node.is_text())
                        .filter_map(|node| node.text())
                        .collect();
                } else if let Some(raw) =
                    nonempty_attr(relation, "table").or_else(|| nonempty_attr(relation, "name"))
                {
                    table_name = raw.replace(['[', ']'], "");
                    table = Some(&table_name);
                    if let Some((prefix, _)) = table_name.split_once('.') {
                        schema = prefix;
                    }
                }
            }
        }
        if table.is_none_or(str::is_empty) && name.contains('_') && !name.contains(' ') {
            table = Some(name);
        }
        let sql = trim(&sql);
        bytes += name.len()
            + internal.len()
            + kind.unwrap_or_default().len()
            + table.unwrap_or_default().len()
            + sql.len()
            + server.len()
            + database.len()
            + schema.len();
        if bytes > MAX_RESPONSE_BYTES || result.len() >= (MAX_NODES - 8) / 17 {
            return Err(BUDGET);
        }
        result.push(json!({
            "Fuente_Datos_Tableau": name,
            "DataSource_Name_Internal": internal,
            "Tipo": kind,
            "Nombre_Tabla_Redshift": table,
            "Query_SQL_Completa": sql,
            "Server": server,
            "Database": database,
            "Schema": schema,
        }));
    }
    Ok(Value::Array(result))
}

pub fn compare_models(payload: &Value) -> Result<Value> {
    let tableau = array(&payload["tableau_keys"])?;
    let power_bi = array(&payload["power_bi_keys"])?;
    let mut lookup = HashMap::<Option<&str>, Vec<usize>>::new();
    for (index, name) in power_bi.iter().enumerate() {
        lookup.entry(comparison_key(name)?).or_default().push(index);
    }
    let mut rows = Vec::new();
    for (index, name) in tableau.iter().enumerate() {
        let matches = lookup.get(&comparison_key(name)?);
        if rows.len() + matches.map_or(1, Vec::len) > (MAX_NODES - 8) / 3 {
            return Err(BUDGET);
        }
        if let Some(matches) = matches {
            rows.extend(matches.iter().map(|right| (index, Some(*right))));
        } else {
            rows.push((index, None));
        }
    }
    Ok(json!(rows))
}

fn comparison_key(value: &Value) -> Result<Option<&str>> {
    if value.is_null() {
        return Ok(None);
    }
    string(value).map(Some)
}
