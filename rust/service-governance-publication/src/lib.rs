use dataviz_pycompat::strip as py_trim;

mod json;

use serde_json::{Map, Value, json};

pub const PROTOCOL: &str = "dataviz.service_governance_publication.v1";
pub const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 1024;
pub const MAX_JSON_NODES: usize = 8_000_000;
pub const MAX_STRING: usize = MAX_INPUT_BYTES;

const REVIEW_VERSION: u8 = 2;
const DATA_EVIDENCE_VERSION: u8 = 1;
const MANAGED: &str = "managed";
const PHYSICAL_FIELD_KEYS: [&str; 7] = [
    "name",
    "physical_type",
    "nullable",
    "precision",
    "scale",
    "time_unit",
    "timezone",
];
const SOURCE_COMPARED_FIELDS: [&str; 5] = [
    "dataset_name",
    "manifest_sha256",
    "logical_content_sha256",
    "total_rows",
    "schema_sha256",
];
const SNAPSHOT_CHANGED: &str = "The authoritative target version or reviewed diff changed after the candidate was created; recreate the publication candidate.";

enum Failure {
    Domain(&'static str, String),
    Reject(&'static str),
}

impl From<&'static str> for Failure {
    fn from(reason: &'static str) -> Self {
        Failure::Reject(reason)
    }
}

type Outcome = Result<Value, Failure>;

fn value_error(message: impl Into<String>) -> Failure {
    Failure::Domain("ValueError", message.into())
}

fn conflict(message: &str) -> Failure {
    Failure::Domain("PublicationConflictError", message.to_owned())
}

fn approval_error(message: &str) -> Failure {
    Failure::Domain("PublicationApprovalError", message.to_owned())
}

fn key_error(key: &str) -> Failure {
    Failure::Domain("KeyError", key.to_owned())
}

fn require_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), Failure> {
    if obj.len() != allowed.len() || !allowed.iter().all(|k| obj.contains_key(*k)) {
        return Err(Failure::Reject("bad_request_keys"));
    }
    Ok(())
}

fn field<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a Value, Failure> {
    obj.get(key).ok_or(Failure::Reject("missing_field"))
}

fn req_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str, Failure> {
    field(obj, key)?
        .as_str()
        .ok_or(Failure::Reject("bad_string_field"))
}

fn req_bool(obj: &Map<String, Value>, key: &str) -> Result<bool, Failure> {
    field(obj, key)?
        .as_bool()
        .ok_or(Failure::Reject("bad_bool_field"))
}

fn req_obj<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a Map<String, Value>, Failure> {
    field(obj, key)?
        .as_object()
        .ok_or(Failure::Reject("bad_object_field"))
}

fn label_of(obj: &Map<String, Value>) -> Result<&str, Failure> {
    let label = req_str(obj, "label")?;
    if label.is_empty() || label.len() > 64 {
        return Err(Failure::Reject("bad_label"));
    }
    Ok(label)
}

fn int_text(value: &Value) -> Option<String> {
    match value {
        Value::Bool(flag) => Some(if *flag { "1" } else { "0" }.to_owned()),
        Value::Number(number) if !json::is_float_token(number.as_str()) => {
            Some(number.as_str().to_owned())
        }
        Value::Number(number) => {
            let parsed: f64 = number.as_str().parse().ok()?;
            if parsed.is_finite() && parsed.fract() == 0.0 {
                let text = format!("{parsed:.0}");
                Some(if text == "-0" { "0".to_owned() } else { text })
            } else {
                None
            }
        }
        _ => None,
    }
}

fn as_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => number.as_str().parse().ok(),
        _ => None,
    }
}

fn py_eq(left: &Value, right: &Value) -> bool {
    let mut pending = vec![(left, right)];
    while let Some((a, b)) = pending.pop() {
        let same = match (a, b) {
            (Value::Null, Value::Null) => true,
            (Value::String(x), Value::String(y)) => x == y,
            (Value::Array(x), Value::Array(y)) => {
                pending.extend(x.iter().zip(y.iter()));
                x.len() == y.len()
            }
            (Value::Object(x), Value::Object(y)) => {
                let mut matched = x.len() == y.len();
                for (key, item) in x {
                    match y.get(key) {
                        Some(other) => pending.push((item, other)),
                        None => matched = false,
                    }
                }
                matched
            }
            (Value::Bool(_) | Value::Number(_), Value::Bool(_) | Value::Number(_)) => {
                match (int_text(a), int_text(b)) {
                    (Some(x), Some(y)) => x == y,
                    _ => {
                        match (as_f64(a), as_f64(b)) {
                            (Some(x), Some(y)) => {
                                let a_float = matches!(a, Value::Number(n) if json::is_float_token(n.as_str()));
                                let b_float = matches!(b, Value::Number(n) if json::is_float_token(n.as_str()));
                                a_float && b_float && x == y
                            }
                            _ => false,
                        }
                    }
                }
            }
            _ => false,
        };
        if !same {
            return false;
        }
    }
    true
}

fn identifier(value: &str) -> Result<String, Failure> {
    let stripped = py_trim(value);
    if stripped.is_empty() {
        return Err(value_error("identifier must not be empty"));
    }
    Ok(stripped.to_owned())
}

fn sha256_field(value: &Value, field_name: &str) -> Result<String, Failure> {
    let Some(text) = value.as_str() else {
        return Err(Failure::Reject("unsupported_sha256_type"));
    };
    let stripped = py_trim(text);
    if stripped.len() != 64 || !stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(value_error(format!(
            "{field_name} must be a lowercase SHA-256 hex digest"
        )));
    }
    Ok(stripped.to_ascii_lowercase())
}

fn payload_sha256(obj: &Map<String, Value>, key: &str, label: &str) -> Result<String, Failure> {
    if obj.get("payload_error") == Some(&Value::Bool(true)) {
        return Err(value_error(format!("{label} must be finite JSON data")));
    }
    Ok(json::canonical_sha256(field(obj, key)?)?)
}

fn op_validate_identifier(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "value"])?;
    Ok(json!(identifier(req_str(obj, "value")?)?))
}

fn op_validate_sha256(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "value", "field_name"])?;
    let field_name = req_str(obj, "field_name")?;
    Ok(json!(sha256_field(field(obj, "value")?, field_name)?))
}

fn op_require_project(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "project_id"])?;
    match field(obj, "project_id")? {
        Value::Null => Err(value_error("publication resource must identify a project")),
        Value::String(project) => Ok(json!(project)),
        _ => Err(Failure::Reject("bad_project_id")),
    }
}

fn op_canonical_sha256(obj: &Map<String, Value>) -> Outcome {
    let keys = if obj.contains_key("payload_error") {
        ["protocol", "op", "label", "payload_error"]
    } else {
        ["protocol", "op", "label", "payload"]
    };
    require_keys(obj, &keys)?;
    let label = label_of(obj)?;
    Ok(json!(payload_sha256(obj, "payload", label)?))
}

fn op_schema_sha256(obj: &Map<String, Value>) -> Outcome {
    let keys = if obj.contains_key("payload_error") {
        ["protocol", "op", "payload_error"]
    } else {
        ["protocol", "op", "fields"]
    };
    require_keys(obj, &keys)?;
    if obj.contains_key("payload_error") {
        return Err(value_error("physical schema must be finite JSON data"));
    }
    let Value::Array(fields) = field(obj, "fields")? else {
        return Err(value_error("physical schema must be an ordered sequence"));
    };
    for item in fields {
        let complete = item.as_object().is_some_and(|entry| {
            PHYSICAL_FIELD_KEYS
                .iter()
                .all(|key| entry.contains_key(*key))
        });
        if !complete {
            return Err(value_error("physical schema field is incomplete"));
        }
    }
    Ok(json!(payload_sha256(obj, "fields", "physical schema")?))
}

fn source_entry(source: &Value) -> Result<Value, Failure> {
    let Some(entry) = source.as_object() else {
        return Err(Failure::Reject("unsupported_source_shape"));
    };
    let get = |key: &'static str| entry.get(key).ok_or_else(|| key_error(key));
    let total_rows = get("total_rows")?;
    let valid_rows = matches!(total_rows, Value::Number(n)
        if !json::is_float_token(n.as_str()) && !n.as_str().starts_with('-'));
    if !valid_rows {
        return Err(value_error("total_rows must be a non-negative integer"));
    }
    let datasource = get("datasource")?;
    let dataset_name = get("dataset_name")?;
    let non_empty = |value: &Value| value.as_str().is_some_and(|text| !text.is_empty());
    if !non_empty(datasource) || !non_empty(dataset_name) {
        return Err(value_error(
            "datasource and dataset_name must be non-empty strings",
        ));
    }
    let manifest = sha256_field(get("manifest_sha256")?, "manifest_sha256")?;
    let logical = sha256_field(get("logical_content_sha256")?, "logical_content_sha256")?;
    let schema = sha256_field(get("schema_sha256")?, "schema_sha256")?;
    Ok(json!({
        "datasource": datasource,
        "dataset_name": dataset_name,
        "manifest_sha256": manifest,
        "logical_content_sha256": logical,
        "total_rows": total_rows,
        "schema_sha256": schema,
    }))
}

fn op_data_evidence(obj: &Map<String, Value>) -> Outcome {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "dataset_binding_sha256",
            "has_legacy_data",
            "sources_present",
            "sources",
        ],
    )?;
    let binding = field(obj, "dataset_binding_sha256")?;
    if binding.is_null() {
        if req_bool(obj, "sources_present")? {
            return Err(value_error(
                "unbound data evidence cannot list managed sources",
            ));
        }
        let status = if req_bool(obj, "has_legacy_data")? {
            "legacy_unbound"
        } else {
            "absent"
        };
        return Ok(json!({
            "evidence_version": DATA_EVIDENCE_VERSION,
            "status": status,
            "immutable": false,
            "dataset_binding_sha256": null,
            "sources": [],
        }));
    }
    let binding = sha256_field(binding, "dataset_binding_sha256")?;
    let Value::Array(sources) = field(obj, "sources")? else {
        return Err(Failure::Reject("bad_sources"));
    };
    let mut normalized = sources
        .iter()
        .map(source_entry)
        .collect::<Result<Vec<_>, _>>()?;
    normalized.sort_by(|left, right| {
        left["datasource"]
            .as_str()
            .cmp(&right["datasource"].as_str())
    });
    if normalized
        .windows(2)
        .any(|pair| pair[0]["datasource"] == pair[1]["datasource"])
    {
        return Err(value_error("duplicate datasource in data evidence"));
    }
    Ok(json!({
        "evidence_version": DATA_EVIDENCE_VERSION,
        "status": MANAGED,
        "immutable": true,
        "dataset_binding_sha256": binding,
        "sources": normalized,
    }))
}

fn subscript<'a>(value: &'a Value, key: &'static str) -> Result<&'a Value, Failure> {
    value
        .as_object()
        .ok_or(Failure::Reject("unsupported_evidence_shape"))?
        .get(key)
        .ok_or_else(|| key_error(key))
}

fn sources_by_name(data: &Value) -> Result<Map<String, Value>, Failure> {
    let Value::Array(items) = subscript(data, "sources")? else {
        return Err(Failure::Reject("unsupported_evidence_shape"));
    };
    let mut by_name = Map::new();
    for item in items {
        let Value::String(name) = subscript(item, "datasource")? else {
            return Err(Failure::Reject("unsupported_datasource_key"));
        };
        by_name.insert(name.clone(), item.clone());
    }
    Ok(by_name)
}

fn data_changes(base: Option<&Value>, target: &Value) -> Outcome {
    let managed = Value::String(MANAGED.to_owned());
    let target_managed = py_eq(subscript(target, "status")?, &managed);
    let base_managed = match base {
        Some(data) if target_managed => py_eq(subscript(data, "status")?, &managed),
        _ => true,
    };
    if !target_managed || !base_managed {
        return Ok(json!({"comparison": "unverifiable", "sources": []}));
    }
    let base_sources = base.map(sources_by_name).transpose()?.unwrap_or_default();
    let target_sources = sources_by_name(target)?;
    let mut names: Vec<&String> = base_sources.keys().chain(target_sources.keys()).collect();
    names.sort();
    names.dedup();
    let mut changes = Vec::with_capacity(names.len());
    for name in names {
        let change = match (base_sources.get(name), target_sources.get(name)) {
            (None, _) => json!({"datasource": name, "change": "added", "changed_fields": []}),
            (_, None) => json!({"datasource": name, "change": "removed", "changed_fields": []}),
            (Some(before), Some(after)) => {
                let mut changed = Vec::new();
                for key in SOURCE_COMPARED_FIELDS {
                    let left = subscript(before, key)?;
                    let right = subscript(after, key)?;
                    if !py_eq(left, right) {
                        changed.push(key);
                    }
                }
                let label = if changed.is_empty() {
                    "unchanged"
                } else {
                    "modified"
                };
                json!({"datasource": name, "change": label, "changed_fields": changed})
            }
        };
        changes.push(change);
    }
    let comparison = if base.is_none() {
        "initial"
    } else {
        "verified"
    };
    Ok(json!({"comparison": comparison, "sources": changes}))
}

fn op_version_diff(obj: &Map<String, Value>) -> Outcome {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "base_ir_present",
            "base_version_present",
            "base_data",
            "target_data",
        ],
    )?;
    let ir_present = req_bool(obj, "base_ir_present")?;
    let version_present = req_bool(obj, "base_version_present")?;
    let base_data = field(obj, "base_data")?;
    if ir_present != version_present || version_present == base_data.is_null() {
        return Err(value_error(
            "base IR, version and data evidence must be all present or all absent",
        ));
    }
    let base = (!base_data.is_null()).then_some(base_data);
    Ok(json!({
        "review_version": REVIEW_VERSION,
        "data_changes": data_changes(base, field(obj, "target_data")?)?,
    }))
}

fn op_resolve_snapshot(obj: &Map<String, Value>) -> Outcome {
    let purpose = req_str(obj, "purpose")?;
    let mut keys = vec![
        "protocol",
        "op",
        "purpose",
        "resource",
        "target_version",
        "snapshot",
    ];
    keys.push(if obj.contains_key("payload_error") {
        "payload_error"
    } else {
        "diff_payload"
    });
    match purpose {
        "create" => keys.push("candidate"),
        "verify" => keys.push("expected"),
        _ => return Err(Failure::Reject("bad_purpose")),
    }
    require_keys(obj, &keys)?;
    let resource = req_obj(obj, "resource")?;
    let snapshot = req_obj(obj, "snapshot")?;
    let target_version = field(obj, "target_version")?;
    let same_resource = ["tenant_id", "organization_id", "project_id"]
        .iter()
        .all(|key| match (resource.get(*key), snapshot.get(*key)) {
            (Some(left), Some(right)) => py_eq(left, right),
            _ => false,
        });
    let same_version = snapshot
        .get("target_version")
        .is_some_and(|version| py_eq(version, target_version));
    if !same_resource || !same_version {
        return Err(conflict(
            "Publication version resolver returned a snapshot for a different resource/version.",
        ));
    }
    let diff_sha256 = payload_sha256(obj, "diff_payload", "publication diff")?;
    if purpose == "verify" {
        let expected = req_obj(obj, "expected")?;
        require_keys(
            expected,
            &["snapshot_checksum", "target_checksum", "diff_sha256"],
        )?;
        if req_str(expected, "snapshot_checksum")? != req_str(expected, "target_checksum")?
            || diff_sha256 != req_str(expected, "diff_sha256")?
        {
            return Err(conflict(SNAPSHOT_CHANGED));
        }
        return Ok(json!({"diff_sha256": diff_sha256}));
    }
    let draft = req_obj(obj, "candidate")?;
    require_keys(
        draft,
        &[
            "expected_published_version",
            "kind",
            "snapshot_checksum",
            "requested_by",
        ],
    )?;
    Ok(json!({
        "diff_sha256": diff_sha256,
        "candidate": {
            "tenant_id": field(resource, "tenant_id")?,
            "organization_id": field(resource, "organization_id")?,
            "project_id": field(resource, "project_id")?,
            "target_version": target_version,
            "expected_published_version": field(draft, "expected_published_version")?,
            "kind": kind_of(draft)?,
            "target_checksum": field(draft, "snapshot_checksum")?,
            "diff_sha256": diff_sha256,
            "requested_by": field(draft, "requested_by")?,
        },
    }))
}

fn kind_of(obj: &Map<String, Value>) -> Result<&str, Failure> {
    match req_str(obj, "kind")? {
        kind @ ("publish" | "rollback") => Ok(kind),
        _ => Err(Failure::Reject("bad_kind")),
    }
}

fn op_activation_plan(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "operation", "kind"])?;
    let rollback = kind_of(obj)? == "rollback";
    match req_str(obj, "operation")? {
        "publish" if rollback => Err(conflict("Rollback candidates must use rollback().")),
        "rollback" if !rollback => Err(conflict("Publication candidates must use publish().")),
        "approve" | "publish" | "rollback" | "activate" => {
            Ok(json!({"action": if rollback { "revert" } else { "publish" }}))
        }
        "review" => {
            let mut actions = vec!["request_publish", "publish"];
            if rollback {
                actions.push("revert");
            }
            Ok(json!({"actions": actions}))
        }
        _ => Err(Failure::Reject("bad_operation")),
    }
}

fn op_approval_request(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "approver_id", "candidate"])?;
    let approver = req_str(obj, "approver_id")?;
    let candidate = req_obj(obj, "candidate")?;
    require_keys(
        candidate,
        &[
            "id",
            "tenant_id",
            "organization_id",
            "project_id",
            "target_version",
            "kind",
            "target_checksum",
            "diff_sha256",
            "requested_by",
        ],
    )?;
    if approver == req_str(candidate, "requested_by")? {
        return Err(approval_error(
            "The publication requester cannot approve the same candidate.",
        ));
    }
    Ok(json!({
        "candidate_id": field(candidate, "id")?,
        "tenant_id": field(candidate, "tenant_id")?,
        "organization_id": field(candidate, "organization_id")?,
        "project_id": field(candidate, "project_id")?,
        "target_version": field(candidate, "target_version")?,
        "kind": kind_of(candidate)?,
        "target_checksum": field(candidate, "target_checksum")?,
        "diff_sha256": field(candidate, "diff_sha256")?,
        "approved_by": approver,
    }))
}

fn op_approval_validation(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "candidate", "approval"])?;
    let candidate = req_obj(obj, "candidate")?;
    require_keys(candidate, &["id", "target_checksum", "diff_sha256"])?;
    let approval = match field(obj, "approval")? {
        Value::Null => {
            return Err(approval_error(
                "Human approval is required before publication.",
            ));
        }
        Value::Object(approval) => approval,
        _ => return Err(Failure::Reject("bad_approval")),
    };
    require_keys(
        approval,
        &["candidate_id", "target_checksum", "diff_sha256"],
    )?;
    let checks = [
        (
            "candidate_id",
            "id",
            "Approval belongs to a different publication candidate.",
        ),
        (
            "target_checksum",
            "target_checksum",
            "Approval version checksum does not match the candidate.",
        ),
        (
            "diff_sha256",
            "diff_sha256",
            "Approval diff hash does not match the candidate.",
        ),
    ];
    for (approval_key, candidate_key, message) in checks {
        if req_str(approval, approval_key)? != req_str(candidate, candidate_key)? {
            return Err(approval_error(message));
        }
    }
    Ok(Value::Null)
}

fn op_replay_fence(obj: &Map<String, Value>) -> Outcome {
    require_keys(
        obj,
        &["protocol", "op", "stage", "actor_id", "candidate", "record"],
    )?;
    let stage = req_str(obj, "stage")?;
    let actor_id = req_str(obj, "actor_id")?;
    let candidate = req_obj(obj, "candidate")?;
    require_keys(
        candidate,
        &[
            "id",
            "target_version",
            "kind",
            "target_checksum",
            "diff_sha256",
            "requested_by",
            "approval_id",
        ],
    )?;
    let record = req_obj(obj, "record")?;
    require_keys(
        record,
        &[
            "candidate_id",
            "target_version",
            "kind",
            "target_checksum",
            "diff_sha256",
            "approved_by",
            "approval_id",
            "published_by",
        ],
    )?;
    if req_str(record, "candidate_id")? != req_str(candidate, "id")? {
        return Err(approval_error(
            "Approval belongs to a different publication candidate.",
        ));
    }
    if req_str(record, "target_checksum")? != req_str(candidate, "target_checksum")?
        || req_str(record, "diff_sha256")? != req_str(candidate, "diff_sha256")?
        || !py_eq(
            field(record, "target_version")?,
            field(candidate, "target_version")?,
        )
        || kind_of(record)? != kind_of(candidate)?
    {
        return Err(approval_error(
            "Approval immutable identity does not match the publication candidate.",
        ));
    }
    if req_str(record, "approved_by")? == req_str(candidate, "requested_by")? {
        return Err(approval_error(
            "The publication requester cannot approve the same candidate.",
        ));
    }
    match stage {
        "approve" => {
            if req_str(record, "approved_by")? != actor_id {
                return Err(conflict(
                    "Publication candidate was already approved by a different actor.",
                ));
            }
            Ok(Value::Null)
        }
        "activate" => {
            if let Value::String(expected_approval) = field(candidate, "approval_id")? {
                let actual_approval = req_str(record, "approval_id")?;
                if actual_approval != expected_approval {
                    return Err(conflict(
                        "Publication approval was already consumed by a different activation.",
                    ));
                }
            }
            if req_str(record, "published_by")? != actor_id {
                return Err(conflict(
                    "Publication approval was already consumed by a different activation.",
                ));
            }
            Ok(Value::Null)
        }
        _ => Err(Failure::Reject("bad_stage")),
    }
}

fn op_rollback_eligibility(obj: &Map<String, Value>) -> Outcome {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "current_version",
            "target_version",
            "published_targets",
        ],
    )?;
    let current = field(obj, "current_version")?;
    let target = field(obj, "target_version")?;
    if current.is_null() {
        return Err(conflict(
            "Cannot roll back a project with no published version.",
        ));
    }
    if py_eq(target, current) {
        return Err(conflict(
            "Rollback target is already the published version.",
        ));
    }
    match field(obj, "published_targets")? {
        Value::Null => Ok(Value::Null),
        Value::Array(targets) if targets.iter().any(|item| py_eq(item, target)) => Ok(Value::Null),
        Value::Array(_) => Err(conflict(
            "Rollback target was never published by this authority.",
        )),
        _ => Err(Failure::Reject("bad_published_targets")),
    }
}

fn dispatch(input: &[u8]) -> Outcome {
    if input.len() > MAX_INPUT_BYTES {
        return Err(Failure::Reject("input_budget"));
    }
    let limits = json::Limits {
        max_depth: MAX_JSON_DEPTH,
        max_nodes: MAX_JSON_NODES,
        max_string: MAX_STRING,
    };
    let parsed = json::parse(input, &limits)?;
    let outcome = route(&parsed);
    json::drop_iterative(parsed);
    outcome
}

fn route(parsed: &Value) -> Outcome {
    let Some(obj) = parsed.as_object() else {
        return Err(Failure::Reject("bad_request_type"));
    };
    if req_str(obj, "protocol")? != PROTOCOL {
        return Err(Failure::Reject("bad_protocol"));
    }
    match req_str(obj, "op")? {
        "validate_identifier" => op_validate_identifier(obj),
        "validate_sha256" => op_validate_sha256(obj),
        "require_project" => op_require_project(obj),
        "canonical_sha256" => op_canonical_sha256(obj),
        "schema_sha256" => op_schema_sha256(obj),
        "data_evidence" => op_data_evidence(obj),
        "version_diff" => op_version_diff(obj),
        "resolve_snapshot" => op_resolve_snapshot(obj),
        "activation_plan" => op_activation_plan(obj),
        "approval_request" => op_approval_request(obj),
        "approval_validation" => op_approval_validation(obj),
        "replay_fence" => op_replay_fence(obj),
        "rollback_eligibility" => op_rollback_eligibility(obj),
        _ => Err(Failure::Reject("unsupported_op")),
    }
}

fn rejected(reason: &str) -> Value {
    json!({"protocol": PROTOCOL, "status": "rejected", "reason": reason})
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match dispatch(input) {
        Ok(result) => json!({"protocol": PROTOCOL, "status": "ok", "result": result}),
        Err(Failure::Domain(class, message)) => json!({
            "protocol": PROTOCOL,
            "status": "error",
            "class": class,
            "message": message,
        }),
        Err(Failure::Reject(reason)) => rejected(reason),
    };
    match serde_json::to_vec(&response) {
        Ok(bytes) if bytes.len() <= MAX_OUTPUT_BYTES => bytes,
        _ => serde_json::to_vec(&rejected("output_budget")).unwrap_or_default(),
    }
}
