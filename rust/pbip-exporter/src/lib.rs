#![forbid(unsafe_code)]

pub mod adapter;
pub mod dax;
pub mod model;
pub mod pbir;
pub mod tmdl;

use crate::model::{
    Dataset, ErrorCode, ExportError, ExportRequest, MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, PBIPFile,
    PBIPProject, PROTOCOL, py_repr_str,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;

fn error_value(code: &str, message: &str, value_error: bool) -> Value {
    json!({
        "protocol": PROTOCOL,
        "status": "error",
        "code": code,
        "message": message,
        "value_error": value_error,
    })
}

fn error_response(code: &str, message: &str, value_error: bool) -> Vec<u8> {
    serde_json::to_vec(&error_value(code, message, value_error)).unwrap_or_else(|_| {
        b"{\"protocol\":\"dataviz.pbip_export.v1\",\"status\":\"error\",\"code\":\"invalid_input\",\"message\":\"serialization error\",\"value_error\":false}".to_vec()
    })
}

struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn json_size(value: &impl Serialize) -> Result<usize, ExportError> {
    let mut count = ByteCount(0);
    serde_json::to_writer(&mut count, value).map_err(|e| ExportError::invalid(e.to_string()))?;
    Ok(count.0)
}

fn input_limit() -> ExportError {
    ExportError {
        code: ErrorCode::InputLimit,
        message: "input byte budget exceeded".to_string(),
        is_value_error: false,
    }
}

fn parse_request(input: &[u8]) -> Result<ExportRequest, ExportError> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(input_limit());
    }
    let req: ExportRequest = serde_json::from_slice(input).map_err(|e| {
        let msg = e.to_string();
        if msg.contains("recursion limit exceeded") {
            ExportError::bounds("expression depth budget exceeded")
        } else {
            ExportError::invalid(format!("invalid request json: {msg}"))
        }
    })?;
    if req.protocol != PROTOCOL {
        return Err(ExportError::invalid(format!(
            "unsupported protocol: {}",
            py_repr_str(&req.protocol)
        )));
    }
    Ok(req)
}

fn build(req: ExportRequest) -> Result<PBIPProject, ExportError> {
    let model = req
        .model
        .as_ref()
        .ok_or_else(|| ExportError::invalid("missing model for build_project"))?;
    adapter::build_project(
        &req.origin,
        req.display_name.as_deref(),
        &req.relationship_strategy,
        model,
        req.datasets,
        req.presentation.as_ref(),
        req.interaction.as_ref(),
    )
}

pub fn build_project(
    input: &[u8],
    datasets: HashMap<String, Dataset>,
) -> Result<Vec<PBIPFile>, Value> {
    let built = parse_request(input).and_then(|mut req| {
        if input.len().saturating_add(json_size(&datasets)?) > MAX_INPUT_BYTES {
            return Err(input_limit());
        }
        req.datasets = datasets;
        let project = build(req)?;
        if json_size(&project)? > MAX_OUTPUT_BYTES {
            return Err(ExportError {
                code: ErrorCode::OutputLimit,
                message: "output byte budget exceeded".to_string(),
                is_value_error: false,
            });
        }
        Ok(project.files)
    });
    built.map_err(|err| error_value(err.code.as_str(), &err.message, err.is_value_error))
}

pub fn process_request(input: &[u8]) -> Result<Value, ExportError> {
    let req = parse_request(input)?;
    match req.operation.as_str() {
        "build_project" => {
            let project = build(req)?;
            Ok(json!({
                "protocol": PROTOCOL,
                "status": "ok",
                "project": project,
            }))
        }
        "expression_to_dax" => {
            let expr = req
                .expression
                .as_ref()
                .ok_or_else(|| ExportError::invalid("missing expression for expression_to_dax"))?;
            let (dax_text, notes) = dax::expression_to_dax(expr, &req.default_entity)?;
            Ok(json!({
                "protocol": PROTOCOL,
                "status": "ok",
                "dax": dax_text,
                "notes": notes,
            }))
        }
        other => Err(ExportError::invalid(format!(
            "unsupported operation: {}",
            py_repr_str(other)
        ))),
    }
}

pub fn process_bytes(input: &[u8]) -> Vec<u8> {
    let response = match process_request(input) {
        Ok(val) => match serde_json::to_vec(&val) {
            Ok(bytes) => bytes,
            Err(e) => return error_response("invalid_input", &e.to_string(), false),
        },
        Err(err) => return error_response(err.code.as_str(), &err.message, err.is_value_error),
    };
    if response.len() > MAX_OUTPUT_BYTES {
        return error_response("output_limit", "output byte budget exceeded", false);
    }
    response
}
