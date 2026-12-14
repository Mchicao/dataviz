use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

use dataviz_pycompat::{
    casefold as casefold_str, is_space as is_py_space, strip as py_strip, truthy as py_truthy,
};

pub struct TmdlFile {
    pub filename: String,
    pub content: String,
}

pub struct FullDatasourceMap {
    pub mapa_fuentes: Map<String, Value>,
    pub columnas_por_tabla: Map<String, Value>,
}

fn normalize_newlines(s: &str) -> Cow<'_, str> {
    if s.contains('\r') {
        Cow::Owned(s.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(s)
    }
}

pub fn py_str(val: &Value) -> String {
    match val {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(val).unwrap_or_default(),
    }
}

fn tmdl_member_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?m)^\s*(?:column|measure)\s+(?:'([^']+)'|"([^"]+)"|([^\s=]+))"#)
            .expect("valid tmdl member regex")
    })
}

fn tmdl_typed_member_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?m)^\s*(column|measure)\s+(?:'([^']+)'|"([^"]+)"|([^\s=]+))"#)
            .expect("valid tmdl typed member regex")
    })
}

fn column_prefix_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?m)^\s*(column)\s+"#).expect("valid column prefix regex"))
}

fn suffix_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^0-9A-Za-z_]+").expect("valid suffix regex"))
}

fn is_calculated_column(contenido: &str, nombre: &str) -> bool {
    let re = column_prefix_regex();
    let mut pos = 0usize;
    while pos <= contenido.len() {
        let Some(caps) = re.captures_at(contenido, pos) else {
            break;
        };
        let full = caps.get(0).expect("full match");
        let col_tok = caps.get(1).expect("column token");
        let rest = &contenido[full.end()..];
        let candidates = [
            rest.strip_prefix('\'')
                .and_then(|s| s.strip_prefix(nombre))
                .and_then(|s| s.strip_prefix('\'')),
            rest.strip_prefix('"')
                .and_then(|s| s.strip_prefix(nombre))
                .and_then(|s| s.strip_prefix('"')),
            rest.strip_prefix(nombre),
        ];
        for after in candidates.into_iter().flatten() {
            if after.trim_start_matches(is_py_space).starts_with('=') {
                return true;
            }
        }
        pos = col_tok.end();
    }
    false
}

pub fn extraer_tabla_redshift_de_datasource(
    datasource: &Map<String, Value>,
) -> Result<Option<String>, &'static str> {
    let mut nombre: Option<Value> = datasource.get("Nombre_Tabla_Redshift").cloned();
    if !nombre.as_ref().is_some_and(py_truthy)
        && let Some(raw_tablas) = datasource.get("tablas")
    {
        let Some(tablas) = raw_tablas.as_array() else {
            return Err("bad_tablas_list");
        };
        for item in tablas {
            let Some(tabla) = item.as_object() else {
                return Err("bad_tabla_entry");
            };
            if tabla.get("tipo").and_then(Value::as_str) == Some("table") {
                nombre = Some(
                    tabla
                        .get("nombre")
                        .cloned()
                        .unwrap_or_else(|| Value::String(String::new())),
                );
                break;
            }
        }
    }

    let Some(val) = nombre else {
        return Ok(None);
    };
    if !py_truthy(&val) {
        return Ok(None);
    }
    let text = py_str(&val);
    if text.contains("Extract") {
        return Ok(None);
    }
    let limpio = text.replace(['[', ']'], "");
    if limpio.contains('.') {
        Ok(Some(limpio.replace('.', "_")))
    } else {
        Ok(Some(limpio))
    }
}

fn leer_tablas_vec(files: &[TmdlFile]) -> Vec<(String, Vec<String>)> {
    let re = tmdl_member_regex();
    let mut tables: Vec<(String, Vec<String>)> = Vec::new();
    let mut index_by_name: HashMap<String, usize> = HashMap::new();
    for file in files {
        let contenido = normalize_newlines(&file.content);
        let nombre_tabla = file.filename.replace(".tmdl", "");
        let mut columnas = Vec::new();
        for caps in re.captures_iter(&contenido) {
            let raw = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))
                .map(|m| m.as_str())
                .unwrap_or("");
            let col_name = py_strip(raw);
            if !col_name.is_empty() {
                columnas.push(col_name.to_owned());
            }
        }
        if let Some(&idx) = index_by_name.get(&nombre_tabla) {
            tables[idx].1 = columnas;
        } else {
            index_by_name.insert(nombre_tabla.clone(), tables.len());
            tables.push((nombre_tabla, columnas));
        }
    }
    tables
}

pub fn leer_tablas_semantic_model(files: &[TmdlFile]) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, cols) in leer_tablas_vec(files) {
        out.insert(
            name,
            Value::Array(cols.into_iter().map(Value::String).collect()),
        );
    }
    out
}

fn leer_tipos_vec(files: &[TmdlFile]) -> Vec<(String, Vec<(String, String)>)> {
    let re = tmdl_typed_member_regex();
    let mut tables: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut index_by_name: HashMap<String, usize> = HashMap::new();
    for file in files {
        let contenido = normalize_newlines(&file.content);
        let mut objetos: Vec<(String, String)> = Vec::new();
        let mut obj_idx: HashMap<String, usize> = HashMap::new();
        for caps in re.captures_iter(&contenido) {
            let kind = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let raw = caps
                .get(2)
                .or_else(|| caps.get(3))
                .or_else(|| caps.get(4))
                .map(|m| m.as_str())
                .unwrap_or("");
            if !raw.is_empty() {
                let nombre = py_strip(raw).to_owned();
                let mut object_kind = kind.to_lowercase();
                if object_kind == "column" && is_calculated_column(&contenido, &nombre) {
                    object_kind = "calculatedcolumn".to_owned();
                }
                if let Some(&idx) = obj_idx.get(&nombre) {
                    objetos[idx].1 = object_kind;
                } else {
                    obj_idx.insert(nombre.clone(), objetos.len());
                    objetos.push((nombre, object_kind));
                }
            }
        }
        let table_name = file
            .filename
            .strip_suffix(".tmdl")
            .unwrap_or(&file.filename)
            .to_owned();
        if let Some(&idx) = index_by_name.get(&table_name) {
            tables[idx].1 = objetos;
        } else {
            index_by_name.insert(table_name.clone(), tables.len());
            tables.push((table_name, objetos));
        }
    }
    tables
}

pub fn leer_tipos_objetos_semantic_model(files: &[TmdlFile]) -> Map<String, Value> {
    let mut out = Map::new();
    for (table_name, objetos) in leer_tipos_vec(files) {
        let mut inner = Map::new();
        for (name, kind) in objetos {
            inner.insert(name, Value::String(kind));
        }
        out.insert(table_name, Value::Object(inner));
    }
    out
}

pub fn mapear_datasource_a_tabla_pbi(
    nombre_interno_ds: &str,
    datasource_info: &Map<String, Value>,
    table_names: &[String],
    mapeo_manual: Option<&Map<String, Value>>,
) -> Result<Option<String>, &'static str> {
    let caption_val = match datasource_info.get("Fuente_Datos_Tableau") {
        Some(v) if py_truthy(v) => v.clone(),
        _ => datasource_info
            .get("nombre")
            .cloned()
            .unwrap_or_else(|| Value::String(String::new())),
    };

    if let Some(manual) = mapeo_manual
        && !manual.is_empty()
    {
        if let Some(mapped) = manual.get(nombre_interno_ds) {
            return Ok(mapped.as_str().map(str::to_owned));
        }
        if let Some(cap_str) = caption_val.as_str()
            && let Some(mapped) = manual.get(cap_str)
        {
            return Ok(mapped.as_str().map(str::to_owned));
        }
    }

    let Some(tabla_redshift) = extraer_tabla_redshift_de_datasource(datasource_info)? else {
        return Ok(None);
    };

    let mut source_label = py_str(&caption_val).replace(['[', ']'], "");
    if let Some((before, _)) = source_label.split_once(" (") {
        source_label = before.to_owned();
    }
    if let Some((_, after)) = source_label.rsplit_once('.') {
        source_label = after.to_owned();
    }
    let replaced = suffix_regex().replace_all(&source_label, "_");
    let source_suffix = replaced.trim_matches('_');
    let suffix = if source_suffix.is_empty() {
        "Datasource"
    } else {
        source_suffix
    };
    let disambiguated = format!("{tabla_redshift}__{suffix}");
    let disambiguated_cf = casefold_str(&disambiguated);
    for tabla_pbi in table_names {
        if casefold_str(tabla_pbi) == disambiguated_cf {
            return Ok(Some(tabla_pbi.clone()));
        }
    }

    if table_names.iter().any(|t| t == &tabla_redshift) {
        return Ok(Some(tabla_redshift));
    }

    let tabla_lower = dataviz_pycompat::py_lower(&tabla_redshift);
    for tabla_pbi in table_names {
        if dataviz_pycompat::py_lower(tabla_pbi) == tabla_lower {
            return Ok(Some(tabla_pbi.clone()));
        }
    }

    for tabla_pbi in table_names {
        let pbi_lower = dataviz_pycompat::py_lower(tabla_pbi);
        if pbi_lower.contains(&tabla_lower) || tabla_lower.contains(&pbi_lower) {
            return Ok(Some(tabla_pbi.clone()));
        }
    }

    Ok(None)
}

pub fn crear_mapa_completo_datasources(
    datasources_tableau: &[Map<String, Value>],
    files: &[TmdlFile],
    mapeo_manual: Option<&Map<String, Value>>,
) -> Result<FullDatasourceMap, &'static str> {
    let tablas_pbi = leer_tablas_vec(files);
    if tablas_pbi.is_empty() {
        return Ok(FullDatasourceMap {
            mapa_fuentes: Map::new(),
            columnas_por_tabla: Map::new(),
        });
    }
    let tipos_por_tabla: HashMap<String, Vec<(String, String)>> =
        leer_tipos_vec(files).into_iter().collect();
    let table_names: Vec<String> = tablas_pbi.iter().map(|(name, _)| name.clone()).collect();

    let mut mapa_fuentes = Map::new();
    for ds in datasources_tableau {
        let nombre_interno_val = match ds.get("DataSource_Name_Internal") {
            Some(v) if py_truthy(v) => v.clone(),
            _ => ds
                .get("nombre_interno")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new())),
        };
        let caption_val = match ds.get("Fuente_Datos_Tableau") {
            Some(v) if py_truthy(v) => v.clone(),
            _ => ds
                .get("nombre")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new())),
        };

        if !py_truthy(&nombre_interno_val) || py_str(&caption_val).contains("Parameters") {
            continue;
        }
        let nombre_interno = py_str(&nombre_interno_val);
        let caption = py_str(&caption_val);

        if let Some(tabla_pbi) =
            mapear_datasource_a_tabla_pbi(&nombre_interno, ds, &table_names, mapeo_manual)?
        {
            mapa_fuentes.insert(nombre_interno.clone(), Value::String(tabla_pbi.clone()));
            if py_truthy(&caption_val) && caption != nombre_interno {
                mapa_fuentes.insert(caption, Value::String(tabla_pbi));
            }
        }
    }

    let mut columnas_por_tabla = Map::new();
    for (tabla_pbi, columnas) in tablas_pbi {
        let mut col_map = Map::new();
        for col in columnas {
            col_map.insert(col.clone(), Value::String(col));
        }
        if let Some(tipos) = tipos_por_tabla.get(&tabla_pbi) {
            for (nombre, kind) in tipos {
                col_map.insert(
                    format!("__kind__:{}", dataviz_pycompat::py_lower(nombre)),
                    Value::String(kind.clone()),
                );
            }
        }
        columnas_por_tabla.insert(tabla_pbi, Value::Object(col_map));
    }

    Ok(FullDatasourceMap {
        mapa_fuentes,
        columnas_por_tabla,
    })
}
