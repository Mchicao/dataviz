use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

type Group = Option<Vec<Map<String, Value>>>;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OperationBatch {
    semantic_ops: Group,
    presentation_ops: Group,
    interaction_ops: Group,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProposalRequest {
    semantic_ops: Group,
    presentation_ops: Group,
    interaction_ops: Group,
    #[serde(default)]
    message: String,
    expected_base_checksum: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DashboardProposalRequest {
    query: Map<String, Value>,
    title: String,
    version_id: Option<String>,
}

fn invalid() -> ServiceError {
    let mut error = ServiceError::new("", 400, "INVALID_AUTHORING_REQUEST");
    error.correlation_id.clear();
    error
}

pub fn authoring_request(name: &str, args: Value) -> ServiceResult<Value> {
    if !args.is_object() {
        return Err(invalid());
    }
    match name {
        "validate_operations" | "preview_operations" => {
            serde_json::from_value::<OperationBatch>(args).and_then(serde_json::to_value)
        }
        "request_authoring_proposal" => {
            serde_json::from_value::<ProposalRequest>(args).and_then(serde_json::to_value)
        }
        "analysis_propose_dashboard" => {
            serde_json::from_value::<DashboardProposalRequest>(args).and_then(serde_json::to_value)
        }
        _ => return Err(invalid()),
    }
    .map_err(|_| invalid())
}
