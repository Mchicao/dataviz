mod mapper;

use mapper::{
    TmdlFile, crear_mapa_completo_datasources, extraer_tabla_redshift_de_datasource,
    leer_tablas_semantic_model, leer_tipos_objetos_semantic_model, mapear_datasource_a_tabla_pbi,
};
use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.datasource_mapper.v1";
pub const MAX_TMDL_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_TOTAL_TMDL_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_INPUT_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_JSON_NODES: usize = 1_500_000;
pub const MAX_ITEMS: usize = 65_536;
pub const MAX_STRING: usize = MAX_TOTAL_TMDL_BYTES;

fn envelope(status: &str, extra: Value) -> Value {
    let mut base = json!({"protocol": PROTOCOL, "status": status});
    if let (Some(target), Value::Object(fields)) = (base.as_object_mut(), extra) {
        target.extend(fields);
    }
    base
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err("bad_request_keys");
    }
    Ok(())
}

fn req_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<&'a str, &'static str> {
    let Some(val) = obj.get(key).and_then(Value::as_str) else {
        return Err("bad_string_field");
    };
    if val.len() > max_len {
        return Err("string_budget");
    }
    Ok(val)
}

fn req_obj<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a Map<String, Value>, &'static str> {
    obj.get(key)
        .and_then(Value::as_object)
        .ok_or("bad_object_field")
}

fn req_opt_str_map<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a Map<String, Value>>, &'static str> {
    match obj.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => {
            if map.len() > MAX_ITEMS {
                return Err("item_budget");
            }
            for (k, v) in map {
                if k.len() > MAX_STRING {
                    return Err("string_budget");
                }
                let Some(s) = v.as_str() else {
                    return Err("bad_manual_mapping_value");
                };
                if s.len() > MAX_STRING {
                    return Err("string_budget");
                }
            }
            Ok(Some(map))
        }
        _ => Err("bad_optional_map"),
    }
}

fn req_str_list(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>, &'static str> {
    let Some(arr) = obj.get(key).and_then(Value::as_array) else {
        return Err("bad_list_field");
    };
    if arr.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err("bad_string_item");
        };
        if s.len() > MAX_STRING {
            return Err("string_budget");
        }
        out.push(s.to_owned());
    }
    Ok(out)
}

fn req_tmdl_files(obj: &Map<String, Value>, key: &str) -> Result<Vec<TmdlFile>, &'static str> {
    let Some(arr) = obj.get(key).and_then(Value::as_array) else {
        return Err("bad_tmdl_files");
    };
    if arr.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut total = 0usize;
    let mut files = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(entry) = item.as_object() else {
            return Err("bad_tmdl_entry");
        };
        require_keys(entry, &["filename", "content"])?;
        let filename = req_str(entry, "filename", 4096)?;
        if !filename.ends_with(".tmdl") || filename.contains('\0') {
            return Err("bad_tmdl_filename");
        }
        let content = req_str(entry, "content", MAX_TMDL_BYTES)?;
        total = total.checked_add(content.len()).ok_or("tmdl_budget")?;
        if total > MAX_TOTAL_TMDL_BYTES {
            return Err("tmdl_budget");
        }
        files.push(TmdlFile {
            filename: filename.to_owned(),
            content: content.to_owned(),
        });
    }
    Ok(files)
}

fn req_datasources_list(
    obj: &Map<String, Value>,
    key: &str,
) -> Result<Vec<Map<String, Value>>, &'static str> {
    let Some(arr) = obj.get(key).and_then(Value::as_array) else {
        return Err("bad_datasources_list");
    };
    if arr.len() > MAX_ITEMS {
        return Err("item_budget");
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(ds) = item.as_object() else {
            return Err("bad_datasource_entry");
        };
        out.push(ds.clone());
    }
    Ok(out)
}

fn execute(input: &[u8]) -> Result<Value, &'static str> {
    if input.len() > MAX_INPUT_BYTES {
        return Err("input_budget");
    }
    let limits = dataviz_json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
        max_number_len: 4400,
    };
    let value = dataviz_json::parse(input, &limits)?;
    let Some(obj) = value.as_object() else {
        return Err("bad_request");
    };
    if obj.get("protocol").and_then(Value::as_str) != Some(PROTOCOL) {
        return Err("protocol_mismatch");
    }
    let Some(op) = obj.get("op").and_then(Value::as_str) else {
        return Err("missing_op");
    };
    match op {
        "extraer_tabla_redshift_de_datasource" => {
            require_keys(obj, &["protocol", "op", "datasource"])?;
            let ds = req_obj(obj, "datasource")?;
            let table = extraer_tabla_redshift_de_datasource(ds)?;
            Ok(envelope("ok", json!({"table": table})))
        }
        "leer_tablas_semantic_model" => {
            require_keys(obj, &["protocol", "op", "tmdl_files"])?;
            let files = req_tmdl_files(obj, "tmdl_files")?;
            let tables = leer_tablas_semantic_model(&files);
            Ok(envelope("ok", json!({"tables": tables})))
        }
        "leer_tipos_objetos_semantic_model" => {
            require_keys(obj, &["protocol", "op", "tmdl_files"])?;
            let files = req_tmdl_files(obj, "tmdl_files")?;
            let types = leer_tipos_objetos_semantic_model(&files);
            Ok(envelope("ok", json!({"types": types})))
        }
        "mapear_datasource_a_tabla_pbi" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "nombre_interno_ds",
                    "datasource_info",
                    "table_names",
                    "mapeo_manual",
                ],
            )?;
            let nombre_interno_ds = req_str(obj, "nombre_interno_ds", MAX_STRING)?;
            let datasource_info = req_obj(obj, "datasource_info")?;
            let table_names = req_str_list(obj, "table_names")?;
            let mapeo_manual = req_opt_str_map(obj, "mapeo_manual")?;
            let table = mapear_datasource_a_tabla_pbi(
                nombre_interno_ds,
                datasource_info,
                &table_names,
                mapeo_manual,
            )?;
            Ok(envelope("ok", json!({"table": table})))
        }
        "crear_mapa_completo_datasources" => {
            require_keys(
                obj,
                &[
                    "protocol",
                    "op",
                    "datasources_tableau",
                    "tmdl_files",
                    "mapeo_manual",
                ],
            )?;
            let datasources = req_datasources_list(obj, "datasources_tableau")?;
            let files = req_tmdl_files(obj, "tmdl_files")?;
            let mapeo_manual = req_opt_str_map(obj, "mapeo_manual")?;
            let full = crear_mapa_completo_datasources(&datasources, &files, mapeo_manual)?;
            Ok(envelope(
                "ok",
                json!({
                    "mapa_fuentes": full.mapa_fuentes,
                    "columnas_por_tabla": full.columnas_por_tabla,
                }),
            ))
        }
        _ => Err("unsupported_op"),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(value) => value,
        Err(reason) => envelope("rejected", json!({"reason": reason})),
    };
    dataviz_stdio::finish_response(PROTOCOL, &response, MAX_OUTPUT_BYTES)
}
