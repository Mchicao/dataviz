#![forbid(unsafe_code)]

pub mod adapter;
pub mod dax;
pub mod model;
pub mod pbir;
pub mod tmdl;

use crate::model::{
    ErrorCode, ExportError, ExportRequest, MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, PROTOCOL, py_repr_str,
};
use serde_json::{Value, json};

fn error_response(code: &str, message: &str, value_error: bool) -> Vec<u8> {
    let payload = json!({
        "protocol": PROTOCOL,
        "status": "error",
        "code": code,
        "message": message,
        "value_error": value_error,
    });
    serde_json::to_vec(&payload).unwrap_or_else(|_| {
        b"{\"protocol\":\"dataviz.pbip_export.v1\",\"status\":\"error\",\"code\":\"invalid_input\",\"message\":\"serialization error\",\"value_error\":false}".to_vec()
    })
}

pub fn process_request(input: &[u8]) -> Result<Value, ExportError> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(ExportError {
            code: ErrorCode::InputLimit,
            message: "input byte budget exceeded".to_string(),
            is_value_error: false,
        });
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
    match req.operation.as_str() {
        "build_project" => {
            let model = req
                .model
                .as_ref()
                .ok_or_else(|| ExportError::invalid("missing model for build_project"))?;
            let project = adapter::build_project(
                &req.origin,
                req.display_name.as_deref(),
                &req.relationship_strategy,
                model,
                req.datasets,
                req.presentation.as_ref(),
                req.interaction.as_ref(),
            )?;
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
