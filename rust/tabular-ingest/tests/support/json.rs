use dataviz_tabular_ingest::{
    ErrorKind, IngestError,
    json_ingest::{JsonLimits, prepare_json_response},
};
use serde_json::{Value, json};

pub fn failure(err: IngestError) -> Value {
    let status = match err.kind {
        ErrorKind::Budget => "budget",
        ErrorKind::Invalid => "invalid",
        ErrorKind::Unsupported => "unsupported",
    };
    json!({"protocol":1,"status":status,"code":err.code,"message":err.message})
}

pub fn run_prepare(body: &[u8], include_values: bool, raw: Value) -> Value {
    let mut limits = JsonLimits::default();
    for (key, value) in raw.as_object().unwrap() {
        let n = value.as_u64().unwrap();
        match key.as_str() {
            "max_bytes" => limits.max_bytes = n as usize,
            "max_rows" => limits.max_rows = n as usize,
            "max_columns" => limits.max_columns = n as usize,
            "max_cells" => limits.max_cells = n as usize,
            "max_nodes" => limits.max_nodes = n as usize,
            "max_depth" => limits.max_depth = n as usize,
            "max_string_bytes" => limits.max_string_bytes = n as usize,
            "max_int_bits" => limits.max_int_bits = n as usize,
            "max_work_units" => limits.max_work_units = n as usize,
            "max_memory_bytes" => limits.max_memory_bytes = n as usize,
            "max_output_bytes" => limits.max_output_bytes = n as usize,
            "deadline_ms" => limits.deadline_ms = n,
            _ => panic!("unexpected JSON fixture limit: {key}"),
        }
    }
    match prepare_json_response(body, include_values, &limits) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
        Err(error) => failure(error),
    }
}
