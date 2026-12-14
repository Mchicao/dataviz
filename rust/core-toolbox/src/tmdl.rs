use crate::args::{
    Failure, Outcome, exact_keys, field, flag, hex_bytes, list, object, strings, text,
};
use crate::py::{self, str_of, truthy};
use serde_json::{Map, Value};

pub fn format_uuid4(bytes: &[u8]) -> String {
    let mut raw = bytes.to_vec();
    raw[6] = (raw[6] & 0x0f) | 0x40;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    let hex: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

pub fn generar_uuid(args: &Map<String, Value>) -> Outcome {
    exact_keys(args, &["random_bytes"])?;
    let bytes = hex_bytes(text(args, "random_bytes")?, 16)?;
    Ok(Value::String(format_uuid4(&bytes)))
}

fn setting(info: &Map<String, Value>, key: &str, default: &str) -> Result<String, Failure> {
    match info.get(key).filter(|value| truthy(value)) {
        Some(value) => str_of(value),
        None => Ok(default.to_owned()),
    }
}

fn optional_text<'a>(info: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, Failure> {
    match info.get(key).filter(|value| truthy(value)) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(Failure::Reject("bad_connection_value")),
    }
}

fn column_type(column: &str) -> &'static str {
    let lowered = column.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lowered.contains(word));
    if has(&["monto", "total", "importe", "cantidad", "dias", "count"]) {
        "double"
    } else if has(&["fecha", "date"]) {
        "dateTime"
    } else {
        "string"
    }
}

fn native_query(server: &str, database: &str, sql: &str) -> String {
    format!(
        "\t\t\tlet Origen = Value.NativeQuery(AmazonRedshift.Database(\"{server}\",\"{database}\"), \"{sql}\", null, [EnableFolding=true]) in Origen"
    )
}

pub fn crear_tabla(args: &Map<String, Value>) -> Outcome {
    exact_keys(
        args,
        &[
            "nombre_tabla",
            "columnas",
            "conexion_info",
            "dev_mode",
            "lineage_tags",
        ],
    )?;
    let nombre = text(args, "nombre_tabla")?;
    let columnas = strings(list(args, "columnas")?)?;
    let info = object(args, "conexion_info")?;
    let dev_mode = flag(args, "dev_mode")?;
    let tags = strings(list(args, "lineage_tags")?)?;
    if tags.len() != columnas.len() + 1 {
        return Err(Failure::Reject("bad_lineage_tags"));
    }
    let quoted = nombre.contains(' ') || nombre.chars().next().is_some_and(py::is_digit);
    let nombre_safe = if quoted {
        format!("'{nombre}'")
    } else {
        nombre.to_owned()
    };
    let mut lines = vec![
        format!("table {nombre_safe}"),
        format!("\tlineageTag: {}", tags[0]),
        String::new(),
    ];
    for (column, tag) in columnas.iter().zip(&tags[1..]) {
        let dtype = column_type(column);
        lines.push(format!("\tcolumn {column}"));
        lines.push(format!("\t\tdataType: {dtype}"));
        lines.push(format!("\t\tlineageTag: {tag}"));
        let summarize = if dtype == "double" { "sum" } else { "none" };
        lines.push(format!("\t\tsummarizeBy: {summarize}"));
        lines.push(format!("\t\tsourceColumn: {column}"));
        lines.push(String::new());
        lines.push("\t\tannotation SummarizationSetBy = Automatic".to_owned());
        if dtype == "double" {
            lines.push("\t\tannotation PBI_FormatHint = {\"isGeneralNumber\":true}".to_owned());
        }
        lines.push(String::new());
    }
    let server = setting(info, "Server", "SERVER_PLACEHOLDER")?;
    let database = setting(info, "Database", "DB_PLACEHOLDER")?;
    let schema = setting(info, "Schema", "public")?;
    let sql = optional_text(info, "Query_SQL_Completa")?;
    let redshift_name = optional_text(info, "Nombre_Tabla_Redshift")?;
    lines.push(format!("\tpartition {nombre_safe} = m"));
    lines.push("\t\tmode: import".to_owned());
    lines.push("\t\tsource =".to_owned());
    let limit_clause = if dev_mode { " LIMIT 1000" } else { "" };
    match sql.filter(|query| *query != "CUSTOM SQL") {
        Some(query) => {
            let mut cleaned = py::strip(query).to_owned();
            if let Some(stripped) = cleaned.strip_suffix(';') {
                cleaned = py::strip(stripped).to_owned();
            }
            if dev_mode && !cleaned.to_lowercase().contains("limit ") {
                cleaned.push_str(limit_clause);
            }
            let escaped = cleaned
                .replace('"', "\"\"")
                .replace('\n', " #(lf) ")
                .replace('\r', "");
            lines.push(native_query(&server, &database, &escaped));
        }
        None => {
            let table = redshift_name.unwrap_or_else(|| nombre.split(' ').next().unwrap_or(""));
            let full = if table.contains('.') {
                table.to_owned()
            } else {
                format!("{schema}.{table}")
            };
            let direct = format!("SELECT * FROM {full}{limit_clause}").replace('"', "\"\"");
            lines.push(native_query(&server, &database, &direct));
        }
    }
    lines.push(String::new());
    lines.push("\tannotation PBI_ResultType = Table".to_owned());
    Ok(Value::String(lines.join("\n")))
}

pub fn generar_medida(args: &Map<String, Value>) -> Outcome {
    exact_keys(args, &["nombre", "formula", "lineage_tag"])?;
    let nombre = str_of(field(args, "nombre")?)?;
    let formula = text(args, "formula")?;
    let tag = text(args, "lineage_tag")?;
    let stripped = py::strip(formula);
    let mut lines = Vec::new();
    if formula.contains('\n') || py::char_len(formula) > 80 {
        lines.push(format!("\tmeasure '{nombre}' = ```"));
        lines.push(format!("\t\t{stripped}"));
        lines.push("\t\t```".to_owned());
    } else {
        lines.push(format!("\tmeasure '{nombre}' = {stripped}"));
    }
    lines.push(format!("\t\tlineageTag: {tag}"));
    lines.push(String::new());
    Ok(Value::String(lines.join("\n")))
}
