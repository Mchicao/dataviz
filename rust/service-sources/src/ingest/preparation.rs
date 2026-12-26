use std::collections::BTreeMap;

use dataviz_data_prep::request::{Request as PrepRequest, Step, Tables};
use dataviz_data_prep::transform;
use dataviz_service_core::{Database, ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ingest::csv::validate_schema;
use crate::types::{
    PhysicalField, PhysicalType, budget_error, canonical_json_bytes, is_pgsrc_id,
    is_valid_source_name, preparation_unavailable_error, sha256_hex, validate_sha256,
};
use dataviz_data_prep::limits::MAX_SOURCE_BYTES as MAX_IMPORT_BYTES;

pub const MAX_PREPARATION_BODY: usize = 2 * MAX_IMPORT_BYTES + 256 * 1024;
pub const MAX_PREPARATION_STEPS: usize = 64;
pub const MAX_STEPS_JSON_BYTES: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreparationAction {
    Preview,
    Create,
    Reimport,
    Recipe,
}

impl PreparationAction {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "preview" => Some(Self::Preview),
            "create" => Some(Self::Create),
            "reimport" => Some(Self::Reimport),
            "recipe" => Some(Self::Recipe),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PreparationRequest {
    pub action: PreparationAction,
    pub source_id: Option<String>,
    pub csv_text: Option<String>,
    pub tables: BTreeMap<String, String>,
    pub steps: Vec<Value>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub base_version: Option<i64>,
    pub base_checksum: Option<String>,
}

impl PreparationRequest {
    pub fn from_json_object(body: &Map<String, Value>) -> ServiceResult<Self> {
        let action_str = body
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::bad_request("Invalid preparation action."))?;
        let action = PreparationAction::parse(action_str)
            .ok_or_else(|| ServiceError::bad_request("Invalid preparation action."))?;
        if action == PreparationAction::Recipe {
            if body.len() != 2 || !body.contains_key("source_id") {
                return Err(ServiceError::bad_request(
                    "Recipe requests accept only action and source_id.",
                ));
            }
            let source_id = body
                .get("source_id")
                .and_then(Value::as_str)
                .ok_or_else(|| ServiceError::bad_request("Invalid source_id."))?;
            validate_preparation_source_id(source_id)?;
            return Ok(Self {
                action,
                source_id: Some(source_id.to_owned()),
                csv_text: None,
                tables: BTreeMap::new(),
                steps: Vec::new(),
                limit: None,
                offset: None,
                base_version: None,
                base_checksum: None,
            });
        }
        let is_write = action != PreparationAction::Preview;
        for key in body.keys() {
            let allowed = matches!(
                key.as_str(),
                "action" | "csv_text" | "tables" | "steps" | "limit" | "offset"
            ) || (is_write
                && matches!(key.as_str(), "source_id" | "base_version" | "base_checksum"));
            if !allowed {
                return Err(ServiceError::bad_request(
                    "Unexpected field in preparation request.",
                ));
            }
        }
        let source_id = if is_write {
            let raw = body
                .get("source_id")
                .and_then(Value::as_str)
                .ok_or_else(|| ServiceError::bad_request("Invalid source_id."))?;
            validate_preparation_source_id(raw)?;
            Some(raw.to_owned())
        } else {
            None
        };
        let (base_version, base_checksum) = if is_write {
            let version = body
                .get("base_version")
                .and_then(Value::as_i64)
                .ok_or_else(|| ServiceError::bad_request("Invalid base_version."))?;
            if version < 1 {
                return Err(ServiceError::bad_request("Invalid base_version."));
            }
            let checksum = body
                .get("base_checksum")
                .and_then(Value::as_str)
                .ok_or_else(|| ServiceError::bad_request("Invalid base_checksum."))?;
            validate_sha256(checksum)?;
            (Some(version), Some(checksum.to_owned()))
        } else {
            (None, None)
        };
        let csv_text = body
            .get("csv_text")
            .and_then(Value::as_str)
            .ok_or_else(|| ServiceError::bad_request("csv_text must be a string."))?;
        let mut tables = BTreeMap::new();
        if let Some(raw_tables) = body.get("tables") {
            let map = raw_tables
                .as_object()
                .ok_or_else(|| ServiceError::bad_request("tables must be an object."))?;
            for (alias, value) in map {
                let text = value.as_str().ok_or_else(|| {
                    ServiceError::bad_request("Auxiliary table values must be strings.")
                })?;
                tables.insert(alias.clone(), text.to_owned());
            }
        }
        let steps = match body.get("steps") {
            None => Vec::new(),
            Some(raw_steps) => raw_steps
                .as_array()
                .ok_or_else(|| ServiceError::bad_request("steps must be an array."))?
                .clone(),
        };
        if steps.len() > MAX_PREPARATION_STEPS {
            return Err(ServiceError::bad_request("The request exceeds 64 steps."));
        }
        let limit = match body.get("limit") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .ok_or_else(|| ServiceError::bad_request("Invalid limit."))?,
            ),
        };
        let offset = match body.get("offset") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .ok_or_else(|| ServiceError::bad_request("Invalid offset."))?,
            ),
        };
        Ok(Self {
            action,
            source_id,
            csv_text: Some(csv_text.to_owned()),
            tables,
            steps,
            limit,
            offset,
            base_version,
            base_checksum,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InvalidStepError {
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
    pub reason: &'static str,
}

impl InvalidStepError {
    pub fn into_service_error(self) -> ServiceError {
        let message = match self.step_index {
            Some(index) => format!("{} (step_index={index}) {}", self.error, self.reason),
            None => self.error,
        };
        ServiceError::new(message, 400, "INVALID_STEP")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparationPreview {
    pub schema: Vec<Value>,
    pub rows: Vec<Value>,
    pub row_count: usize,
    pub next_offset: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecipeResponse {
    pub source_id: String,
    pub steps: Vec<Value>,
}

#[derive(Debug, Clone)]
pub struct PreparedCommitPayload {
    pub source_id: String,
    pub base_version: i64,
    pub base_checksum: String,
    pub csv_bytes: Vec<u8>,
    pub create_schema: Option<Vec<PhysicalField>>,
    pub retyped: Vec<PhysicalField>,
    pub preparation: RecipeResponse,
    pub input_sha256: String,
}

#[derive(Debug, Clone)]
pub enum PreparationResponse {
    Preview(PreparationPreview),
    Recipe(RecipeResponse),
    Commit(PreparedCommitPayload),
}

pub fn validate_preparation_source_id(source_id: &str) -> ServiceResult<()> {
    if !is_valid_source_name(source_id) || is_pgsrc_id(source_id) || source_id.contains('\0') {
        return Err(ServiceError::bad_request("Invalid source_id."));
    }
    Ok(())
}

fn valid_error_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 80
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub async fn fetch_recipe(
    db: &Database,
    tenant_id: &str,
    project_id: &str,
    principal_id: &str,
    source_id: &str,
) -> ServiceResult<RecipeResponse> {
    validate_preparation_source_id(source_id)?;
    let tx = db.transaction(tenant_id).await?;
    let row = tx
        .query_opt(
            "SELECT preparation FROM authoring_mutations \
             WHERE tenant_id=$1::text AND project_id=$2::text AND created_by=$3::text \
             AND preparation IS NOT NULL AND preparation->>'source_id'=$4::text \
             ORDER BY base_version DESC LIMIT 1",
            &[&tenant_id, &project_id, &principal_id, &source_id],
        )
        .await?;
    tx.commit().await?;
    if let Some(row) = row {
        let saved: Option<Value> = row.try_get("preparation").map_err(ServiceError::internal)?;
        if let Some(Value::Object(map)) = saved {
            let saved_source = map
                .get("source_id")
                .and_then(Value::as_str)
                .unwrap_or(source_id)
                .to_owned();
            let steps = map
                .get("steps")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            return Ok(RecipeResponse {
                source_id: saved_source,
                steps,
            });
        }
    }
    Ok(RecipeResponse {
        source_id: source_id.to_owned(),
        steps: Vec::new(),
    })
}

pub fn prepare(
    request: &PreparationRequest,
    idempotency_key: &str,
) -> Result<PreparationResponse, ServiceError> {
    let csv_text = request
        .csv_text
        .as_deref()
        .ok_or_else(|| ServiceError::bad_request("csv_text must be a string."))?;
    if request.steps.len() > MAX_PREPARATION_STEPS {
        return Err(ServiceError::bad_request("The request exceeds 64 steps."));
    }
    let write = matches!(
        request.action,
        PreparationAction::Create | PreparationAction::Reimport
    );
    if write {
        if idempotency_key.is_empty() || idempotency_key.len() > 255 {
            return Err(ServiceError::bad_request(
                "A bounded idempotency key is required.",
            ));
        }
        let version = request
            .base_version
            .ok_or_else(|| ServiceError::bad_request("Invalid base_version."))?;
        if version < 1 {
            return Err(ServiceError::bad_request("Invalid base_version."));
        }
        let checksum = request
            .base_checksum
            .as_deref()
            .ok_or_else(|| ServiceError::bad_request("Invalid base_checksum."))?;
        validate_sha256(checksum)?;
        let source_id = request
            .source_id
            .as_deref()
            .ok_or_else(|| ServiceError::bad_request("Invalid source_id."))?;
        validate_preparation_source_id(source_id)?;
    }

    let combined_bytes = request
        .tables
        .values()
        .fold(csv_text.len(), |acc, text| acc.saturating_add(text.len()));
    let steps_value = Value::Array(request.steps.clone());
    let steps_json = canonical_json_bytes(&steps_value)?;
    if combined_bytes > MAX_IMPORT_BYTES || steps_json.len() > MAX_STEPS_JSON_BYTES {
        return Err(budget_error(
            "Preparation inputs exceed the import byte budget.",
        ));
    }

    let typed_steps = request
        .steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            Step::deserialize(step).map_err(|_| {
                InvalidStepError {
                    error: "invalid_step".into(),
                    step_index: Some(index),
                    reason: "A field is missing, unknown or has an invalid value.",
                }
                .into_service_error()
            })
        })
        .collect::<Result<Vec<Step>, _>>()?;
    let tables = if request.tables.is_empty() {
        None
    } else {
        Some(Tables(
            request
                .tables
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ))
    };
    let prep_req = PrepRequest {
        csv_text: csv_text.to_owned(),
        tables,
        steps: typed_steps,
        limit: Some(if write {
            1
        } else {
            request.limit.unwrap_or(10)
        }),
        offset: Some(if write {
            0
        } else {
            request.offset.unwrap_or(0)
        }),
        include_csv: Some(write),
    };
    let raw_output = transform(&prep_req).map_err(|err| {
        if !valid_error_code(err.code) {
            return preparation_unavailable_error("Data preparation failed.");
        }
        InvalidStepError {
            error: err.code.to_owned(),
            step_index: err
                .step_index
                .filter(|&index| index < MAX_PREPARATION_STEPS),
            reason: err.message,
        }
        .into_service_error()
    })?;
    let parsed: Value = serde_json::from_slice(&raw_output)
        .map_err(|_| preparation_unavailable_error("Data preparation returned invalid output."))?;
    let obj = parsed.as_object().ok_or_else(|| {
        preparation_unavailable_error("Data preparation returned invalid output.")
    })?;
    if let Some(error_val) = obj.get("error") {
        let code = error_val
            .as_str()
            .filter(|text| valid_error_code(text))
            .ok_or_else(|| preparation_unavailable_error("Data preparation failed."))?;
        let step_index = obj
            .get("step_index")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .filter(|&idx| idx < MAX_PREPARATION_STEPS);
        return Err(InvalidStepError {
            error: code.to_owned(),
            step_index,
            reason: "",
        }
        .into_service_error());
    }
    let schema = obj
        .get("schema")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| {
            preparation_unavailable_error("Data preparation returned invalid schema.")
        })?;
    let rows = obj
        .get("rows")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| preparation_unavailable_error("Data preparation returned invalid rows."))?;
    let row_count = obj
        .get("row_count")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| {
            preparation_unavailable_error("Data preparation returned invalid row_count.")
        })?;
    if !obj.contains_key("next_offset") {
        return Err(preparation_unavailable_error(
            "Data preparation returned invalid next_offset.",
        ));
    }
    let next_offset = match obj.get("next_offset") {
        Some(Value::Null) | None => None,
        Some(val) => Some(
            val.as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| {
                    preparation_unavailable_error("Data preparation returned invalid next_offset.")
                })?,
        ),
    };
    if !write {
        return Ok(PreparationResponse::Preview(PreparationPreview {
            schema,
            rows,
            row_count,
            next_offset,
        }));
    }
    let csv_out = obj
        .get("csv_text")
        .and_then(Value::as_str)
        .ok_or_else(|| preparation_unavailable_error("Data preparation did not emit CSV text."))?;
    let prepared_schema = {
        let stripped: Vec<Value> = schema
            .iter()
            .map(|item| match item {
                Value::Object(map) => {
                    let mut cleaned = Map::new();
                    for (key, value) in map {
                        if key != "suggested_type" {
                            cleaned.insert(key.clone(), value.clone());
                        }
                    }
                    Value::Object(cleaned)
                }
                other => other.clone(),
            })
            .collect();
        validate_schema(&Value::Array(stripped))?
    };
    let (create_schema, retyped) = if request.action == PreparationAction::Create {
        (Some(prepared_schema), Vec::new())
    } else {
        let retyped = prepared_schema
            .into_iter()
            .filter(|field| {
                field.physical_type != PhysicalType::String
                    || request.steps.iter().any(|step| {
                        step["op"] == "change_type" && step["column"] == field.name.as_str()
                    })
            })
            .collect();
        (None, retyped)
    };
    let mut tables_json = Map::new();
    for (alias, text) in &request.tables {
        tables_json.insert(alias.clone(), Value::String(text.clone()));
    }
    let mut inputs = Map::new();
    inputs.insert("csv_text".into(), Value::String(csv_text.to_owned()));
    inputs.insert("tables".into(), Value::Object(tables_json));
    inputs.insert("steps".into(), Value::Array(request.steps.clone()));
    let input_sha256 = sha256_hex(&canonical_json_bytes(&Value::Object(inputs))?);
    let source_id = request.source_id.clone().unwrap_or_default();
    Ok(PreparationResponse::Commit(PreparedCommitPayload {
        source_id: source_id.clone(),
        base_version: request.base_version.unwrap_or_default(),
        base_checksum: request.base_checksum.clone().unwrap_or_default(),
        csv_bytes: csv_out.as_bytes().to_vec(),
        create_schema,
        retyped,
        preparation: RecipeResponse {
            source_id,
            steps: request.steps.clone(),
        },
        input_sha256,
    }))
}
