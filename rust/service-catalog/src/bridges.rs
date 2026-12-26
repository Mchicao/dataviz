use serde_json::{Map, Value, json};

use dataviz_service_core::{ServiceError, ServiceResult};

pub(crate) fn call_domain_core(op: &str, fields: Map<String, Value>) -> ServiceResult<Value> {
    let mut request = Map::with_capacity(fields.len() + 2);
    request.insert(
        "protocol".to_owned(),
        Value::String(dataviz_service_domain_core::PROTOCOL.to_owned()),
    );
    request.insert("op".to_owned(), Value::String(op.to_owned()));
    request.extend(fields);

    let encoded = serde_json::to_vec(&Value::Object(request)).map_err(ServiceError::internal)?;
    let raw = dataviz_service_domain_core::run(&encoded);
    let response: Value = serde_json::from_slice(&raw).map_err(ServiceError::internal)?;
    let Some(obj) = response.as_object() else {
        return Err(ServiceError::internal("invalid domain core response shape"));
    };
    if obj.get("protocol").and_then(Value::as_str) != Some(dataviz_service_domain_core::PROTOCOL) {
        return Err(ServiceError::internal("invalid domain core protocol"));
    }
    match obj.get("status").and_then(Value::as_str) {
        Some("ok") if obj.len() == 3 => obj
            .get("result")
            .cloned()
            .ok_or_else(|| ServiceError::internal("missing domain core result")),
        Some("error") if obj.len() == 4 => {
            let class = obj
                .get("class")
                .and_then(Value::as_str)
                .ok_or_else(|| ServiceError::internal("invalid domain core error class"))?;
            let message = obj
                .get("message")
                .and_then(Value::as_str)
                .ok_or_else(|| ServiceError::internal("invalid domain core error message"))?;
            Err(map_domain_core_error(class, message))
        }
        _ => {
            let reason = obj
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("rejected");
            Err(ServiceError::internal(format!(
                "domain core rejected {op}: {reason}"
            )))
        }
    }
}

fn map_domain_core_error(class: &str, message: &str) -> ServiceError {
    match class {
        "ValueError" => ServiceError::bad_request(message),
        "LastOwnerError" => ServiceError::new(
            "The workspace must keep at least one owner.",
            409,
            "LAST_OWNER",
        ),
        "InvitationInvalidError" => {
            ServiceError::new("Invitation is not valid.", 404, "INVITATION_INVALID")
        }
        _ => ServiceError::internal(format!("unexpected domain core error class: {class}")),
    }
}

pub(crate) fn domain_text(value: Value) -> ServiceResult<String> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ServiceError::internal("domain core expected string result"))
}

pub(crate) fn domain_exact_i64(value: &Value) -> ServiceResult<i64> {
    exact_i64(value).ok_or_else(|| ServiceError::internal("domain core expected integer result"))
}

pub(crate) fn domain_unit(value: Value) -> ServiceResult<()> {
    if value.is_null() {
        Ok(())
    } else {
        Err(ServiceError::internal("domain core expected null result"))
    }
}

pub(crate) fn domain_object(value: Value) -> ServiceResult<Map<String, Value>> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(ServiceError::internal("domain core expected object result")),
    }
}

pub(crate) fn call_governance_canonical_sha256(
    label: &str,
    payload: &Value,
) -> ServiceResult<String> {
    let request = json!({
        "protocol": dataviz_service_governance_publication::PROTOCOL,
        "op": "canonical_sha256",
        "label": label,
        "payload": payload,
    });
    let encoded = serde_json::to_vec(&request).map_err(ServiceError::internal)?;
    let raw = dataviz_service_governance_publication::run(&encoded);
    let response: Value = serde_json::from_slice(&raw).map_err(ServiceError::internal)?;
    let Some(obj) = response.as_object() else {
        return Err(ServiceError::internal(
            "invalid governance publication response shape",
        ));
    };
    if obj.get("protocol").and_then(Value::as_str)
        != Some(dataviz_service_governance_publication::PROTOCOL)
    {
        return Err(ServiceError::internal(
            "invalid governance publication protocol",
        ));
    }
    match obj.get("status").and_then(Value::as_str) {
        Some("ok") if obj.len() == 3 => obj
            .get("result")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| ServiceError::internal("governance publication expected string digest")),
        Some("error") if obj.len() == 4 => {
            let message = obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Invalid publication payload.");
            Err(ServiceError::bad_request(message))
        }
        _ => {
            let reason = obj
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("rejected");
            Err(ServiceError::internal(format!(
                "governance publication rejected: {reason}"
            )))
        }
    }
}

pub(crate) enum CredentialBridgeOutcome {
    Ok(Map<String, Value>),
    DecryptionError,
}

pub(crate) fn call_connector_credentials(
    op: &str,
    fields: Map<String, Value>,
) -> ServiceResult<CredentialBridgeOutcome> {
    let mut request = Map::with_capacity(fields.len() + 2);
    request.insert(
        "protocol".to_owned(),
        Value::String(dataviz_service_connector_credentials::PROTOCOL.to_owned()),
    );
    request.insert("op".to_owned(), Value::String(op.to_owned()));
    request.extend(fields);

    let encoded = serde_json::to_vec(&Value::Object(request)).map_err(ServiceError::internal)?;
    let raw = dataviz_service_connector_credentials::run(&encoded);
    let response: Value = serde_json::from_slice(&raw).map_err(ServiceError::internal)?;
    let Some(obj) = response.as_object() else {
        return Err(ServiceError::internal(
            "invalid connector credentials response shape",
        ));
    };
    if obj.get("protocol").and_then(Value::as_str)
        != Some(dataviz_service_connector_credentials::PROTOCOL)
    {
        return Err(ServiceError::internal(
            "invalid connector credentials protocol",
        ));
    }
    match obj.get("status").and_then(Value::as_str) {
        Some("ok") if obj.len() == 3 => match obj.get("result") {
            Some(Value::Object(map)) => Ok(CredentialBridgeOutcome::Ok(map.clone())),
            _ => Err(ServiceError::internal(
                "connector credentials expected object result",
            )),
        },
        Some("value_error") if obj.len() == 4 => {
            let message = obj
                .get("message")
                .and_then(Value::as_str)
                .ok_or_else(|| ServiceError::internal("invalid connector credentials message"))?;
            Err(ServiceError::bad_request(message))
        }
        Some("sanitized_service_error") if obj.len() == 6 => {
            let status_code = obj
                .get("status_code")
                .and_then(exact_i64)
                .and_then(|v| u16::try_from(v).ok())
                .ok_or_else(|| ServiceError::internal("invalid connector credentials status"))?;
            let error_code = obj
                .get("error_code")
                .and_then(Value::as_str)
                .ok_or_else(|| ServiceError::internal("invalid connector credentials code"))?;
            let message = obj
                .get("message")
                .and_then(Value::as_str)
                .ok_or_else(|| ServiceError::internal("invalid connector credentials message"))?;
            Err(ServiceError::new(message, status_code, error_code))
        }
        Some("credential_decryption_error") if obj.len() == 3 => {
            Ok(CredentialBridgeOutcome::DecryptionError)
        }
        Some("validation_error") if obj.len() == 4 => {
            let message = first_validation_message(obj.get("errors"));
            Err(ServiceError::new(
                message,
                400,
                "INVALID_CONNECTOR_CREDENTIAL",
            ))
        }
        _ => {
            let reason = obj
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("rejected");
            Err(ServiceError::internal(format!(
                "connector credentials rejected {op}: {reason}"
            )))
        }
    }
}

fn first_validation_message(errors: Option<&Value>) -> String {
    errors
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(Value::as_object)
        .and_then(|item| item.get("msg"))
        .and_then(Value::as_str)
        .unwrap_or("Invalid connector credential payload.")
        .to_owned()
}

pub(crate) fn exact_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => {
            let token = number.as_str();
            if token.bytes().any(|b| matches!(b, b'.' | b'e' | b'E')) {
                None
            } else {
                token.parse::<i64>().ok()
            }
        }
        _ => None,
    }
}

pub(crate) fn number_is_integer_token(number: &serde_json::Number) -> bool {
    !number
        .as_str()
        .bytes()
        .any(|b| matches!(b, b'.' | b'e' | b'E'))
}

pub(crate) fn json_str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(quote);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

pub(crate) fn is_valid_prefixed_hex_id(value: &str, prefix: &str, hex_len: usize) -> bool {
    let Some(rest) = value.strip_prefix(prefix) else {
        return false;
    };
    rest.len() == hex_len
        && rest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn random_bytes_32() -> ServiceResult<[u8; 32]> {
    use aes_gcm::aead::Generate;
    <[u8; 32]>::try_generate().map_err(ServiceError::internal)
}

pub(crate) fn random_bytes_12() -> ServiceResult<[u8; 12]> {
    use aes_gcm::aead::Generate;
    <[u8; 12]>::try_generate().map_err(ServiceError::internal)
}
