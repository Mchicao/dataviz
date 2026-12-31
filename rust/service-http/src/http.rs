use std::io::{self, Write};
use std::time::Duration;

use axum::body::{Body, BodyDataStream, Bytes, to_bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use bytes::BytesMut;
use dataviz_service_core::{ServiceError, ServiceResult};
use futures_util::StreamExt;
use serde_json::{Value, json};

pub const MAX_JSON_BODY_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_SILENCE: Duration = Duration::from_secs(30);

pub(crate) fn error(status: u16, code: &str) -> ServiceError {
    let mut e = ServiceError::new("", status, code);
    e.correlation_id.clear();
    e
}

pub(crate) fn invalid(code: &str) -> ServiceError {
    error(400, code)
}
pub(crate) fn explained(status: u16, code: &str, message: String) -> ServiceError {
    ServiceError {
        message,
        ..error(status, code)
    }
}
pub(crate) fn denied() -> ServiceError {
    error(403, "ACCESS_DENIED")
}
pub(crate) fn unavailable(code: &str) -> ServiceError {
    error(503, code)
}
pub(crate) fn hide_missing(e: ServiceError) -> ServiceError {
    if e.code == "RESOURCE_NOT_FOUND" {
        denied()
    } else {
        e
    }
}
pub(crate) fn bad_input(e: ServiceError, code: &str) -> ServiceError {
    if e.code == "BAD_REQUEST" {
        invalid(code)
    } else {
        e
    }
}

pub(crate) fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

pub(crate) fn too_large() -> ServiceError {
    ServiceError::new("Request body too large.", 413, "REQUEST_BODY_TOO_LARGE")
}

pub(crate) fn timed_out() -> ServiceError {
    error(408, "REQUEST_TIMEOUT")
}

pub(crate) fn check_length(headers: &HeaderMap, limit: usize) -> ServiceResult<()> {
    let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
    if let Some(value) = lengths.next() {
        let text = value.to_str().map_err(|_| invalid("BAD_REQUEST"))?;
        if lengths.next().is_some()
            || text.is_empty()
            || !text.bytes().all(|b| b.is_ascii_digit())
            || headers.contains_key(header::TRANSFER_ENCODING)
        {
            return Err(invalid("BAD_REQUEST"));
        }
        if text.parse::<usize>().map_or(true, |size| size > limit) {
            return Err(too_large());
        }
    }
    Ok(())
}

pub async fn read_bounded_body(
    headers: &HeaderMap,
    body: Body,
    limit: usize,
) -> ServiceResult<Bytes> {
    check_length(headers, limit)?;
    tokio::time::timeout(Duration::from_secs(30), to_bytes(body, limit))
        .await
        .map_err(|_| timed_out())?
        .map_err(|_| too_large())
}

pub(crate) async fn next_chunk(
    stream: &mut BodyDataStream,
    silence: Duration,
) -> ServiceResult<Option<Bytes>> {
    tokio::time::timeout(silence, stream.next())
        .await
        .map_err(|_| timed_out())?
        .transpose()
        .map_err(|_| invalid("BAD_REQUEST"))
}

pub(crate) async fn read_paced_body(
    headers: &HeaderMap,
    body: Body,
    limit: usize,
    silence: Duration,
    total: Duration,
) -> ServiceResult<Bytes> {
    check_length(headers, limit)?;
    let mut stream = body.into_data_stream();
    let receive = async {
        let mut out = BytesMut::new();
        while let Some(chunk) = next_chunk(&mut stream, silence).await? {
            if chunk.len() > limit - out.len() {
                return Err(too_large());
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out.freeze())
    };
    tokio::time::timeout(total, receive)
        .await
        .map_err(|_| timed_out())?
}

pub(crate) fn parse(bytes: &[u8], code: &str) -> ServiceResult<Value> {
    dataviz_json::parse_with(
        bytes,
        &dataviz_json::Limits {
            max_depth: 96,
            max_nodes: 1_500_000,
            max_string: bytes.len(),
            max_number_len: 4300,
        },
        &dataviz_json::Policy {
            big_int: dataviz_json::BigInt::Reject("json_integer_out_of_range"),
            negative_zero: dataviz_json::NegativeZero::Integer,
            non_finite: "json_non_finite",
        },
    )
    .map_err(|_| invalid(code))
}

pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> ServiceResult<T> + Send + 'static,
) -> ServiceResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| ServiceError::internal("HTTP worker failed"))?
}

pub(crate) async fn read_json(
    headers: &HeaderMap,
    body: Body,
    limit: usize,
    code: &'static str,
) -> ServiceResult<Value> {
    let bytes = read_bounded_body(headers, body, limit).await?;
    blocking(move || parse(&bytes, code)).await
}

pub(crate) fn checksum(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn text(value: &Value, min: usize, max: usize) -> bool {
    value
        .as_str()
        .is_some_and(|s| (min..=max).contains(&s.chars().count()))
}

pub(crate) fn fields(value: &Value, keys: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|m| m.keys().all(|k| keys.contains(&k.as_str())))
}

pub(crate) fn decimal(s: &str, width: usize) -> Option<u64> {
    if s.len() > width || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

pub(crate) fn expected_generation(headers: &HeaderMap) -> ServiceResult<Option<i64>> {
    let mut values = headers.get_all(header::IF_MATCH).iter();
    let Some(raw) = values.next() else {
        return Err(error(428, "IF_MATCH_REQUIRED"));
    };
    let malformed = || invalid("INVALID_IF_MATCH");
    let tag = raw.to_str().map_err(|_| malformed())?;
    let digits = tag
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(malformed)?;
    let generation = digits.parse::<i64>().map_err(|_| malformed())?;
    if generation < 0 || generation.to_string() != digits || values.next().is_some() {
        return Err(malformed());
    }
    Ok(Some(generation))
}

pub(crate) fn checked_key(headers: &HeaderMap, code: &str) -> ServiceResult<String> {
    let key = header_value(headers, "idempotency-key").trim();
    if key.is_empty() || key.len() > 255 || headers.get_all("idempotency-key").iter().count() != 1 {
        return Err(invalid(code));
    }
    Ok(key.to_owned())
}

pub(crate) fn response(status: u16, body: impl Into<Body>, content_type: &'static str) -> Response {
    let mut out = Response::new(body.into());
    *out.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    out.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    out
}

pub(crate) fn json_bytes(status: u16, body: Vec<u8>) -> Response {
    response(status, body, "application/json")
}

pub(crate) fn failure(e: ServiceError) -> Response {
    let code = if e.code == "INTERNAL_ERROR" {
        "INTERNAL_SERVER_ERROR"
    } else {
        e.code.as_str()
    };
    let mut payload = json!({"error":code});
    if !e.correlation_id.is_empty() {
        payload["correlation_id"] = Value::String(e.correlation_id);
    } else if code == "WORKER_TENANT_UNSERVED" {
        payload["detail"] = json!("No worker is configured for this organization.");
    } else if let Some(detail) = crate::identity::oidc_detail(code)
        && e.message == detail
    {
        payload["detail"] = json!(detail);
    } else if !e.message.is_empty()
        && (e.code.starts_with("EXTERNAL_SOURCE_")
            || e.code.starts_with("POWER_BI_EXPORT_")
            || matches!(
                e.code.as_str(),
                "INVALID_MODEL_CSV"
                    | "TABULAR_INPUT_TOO_LARGE"
                    | "AUTHORING_CONFLICT"
                    | "INVALID_ANALYSIS_QUERY"
                    | "INVALID_ANALYSIS_REQUEST"
                    | "INVALID_QUERY"
                    | "POLICY_VIOLATION"
                    | "QUERY_EXECUTION_ERROR"
                    | "SEMANTIC_RLS_FORBIDDEN"
                    | "INVALID_AUTHORING_REQUEST"
                    | "INVALID_AUTHORING_ROLLBACK"
                    | "CONNECTOR_MULTI_SECRET_UNSUPPORTED"
            ))
    {
        payload["detail"] = Value::String(e.message);
    }
    response(e.status, payload.to_string(), "application/json")
}

pub(crate) async fn reply(status: u16, body: Value) -> ServiceResult<Response> {
    Ok(json_bytes(
        status,
        blocking(move || JsonModelEncoder::render(&body, None)).await?,
    ))
}

pub(crate) async fn ok(body: Value) -> ServiceResult<Response> {
    reply(200, body).await
}

pub struct JsonModelEncoder;

struct Output {
    bytes: Vec<u8>,
    max: usize,
}

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.max.saturating_sub(self.bytes.len()) {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Output {
    fn item(&mut self, value: &Value, depth: usize) -> io::Result<()> {
        if depth > 256 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        match value {
            Value::Object(map) => {
                self.write_all(b"{")?;
                for (i, (key, value)) in map.iter().enumerate() {
                    if i != 0 {
                        self.write_all(b",")?;
                    }
                    serde_json::to_writer(&mut *self, key)?;
                    self.write_all(b":")?;
                    self.item(value, depth + 1)?;
                }
                self.write_all(b"}")
            }
            Value::Array(values) => {
                self.write_all(b"[")?;
                for (i, value) in values.iter().enumerate() {
                    if i != 0 {
                        self.write_all(b",")?;
                    }
                    self.item(value, depth + 1)?;
                }
                self.write_all(b"]")
            }
            Value::Number(n) if n.as_str().contains(['.', 'e', 'E']) => {
                match n.as_f64().filter(|n| n.is_finite()) {
                    Some(n) => self.write_all(dataviz_pycompat::float_repr(n).as_bytes()),
                    None => self.write_all(b"null"),
                }
            }
            other => Ok(serde_json::to_writer(self, other)?),
        }
    }
}

impl JsonModelEncoder {
    pub fn render(value: &Value, max_bytes: Option<usize>) -> ServiceResult<Vec<u8>> {
        let mut out = Output {
            bytes: Vec::new(),
            max: max_bytes.unwrap_or(usize::MAX),
        };
        out.item(value, 0).map_err(|e| {
            if e.kind() == io::ErrorKind::FileTooLarge {
                error(413, "QUERY_RESULT_TOO_LARGE")
            } else {
                ServiceError::internal("JSON render failure")
            }
        })?;
        Ok(out.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    #[test]
    fn expected_generation_requires_one_strong_numeric_tag() {
        let mut headers = HeaderMap::new();
        assert_eq!(expected_generation(&headers).unwrap_err().status, 428);
        for bad in ["1", "W/\"1\"", "*", "\"-1\"", "\"01\"", "\"1\", \"2\""] {
            headers.insert(header::IF_MATCH, bad.parse().unwrap());
            assert_eq!(expected_generation(&headers).unwrap_err().status, 400);
        }
        headers.insert(header::IF_MATCH, "\"7\"".parse().unwrap());
        assert_eq!(expected_generation(&headers).unwrap(), Some(7));
        headers.append(header::IF_MATCH, "\"7\"".parse().unwrap());
        assert!(expected_generation(&headers).is_err());
    }

    const LONG: Duration = Duration::from_secs(60);
    const SHORT: Duration = Duration::from_millis(100);

    fn dripping(chunks: usize, pause: Duration) -> Body {
        Body::from_stream(stream::unfold(0, move |sent| async move {
            if sent == chunks {
                return None;
            }
            tokio::time::sleep(pause).await;
            Some((Ok::<_, io::Error>(Bytes::from_static(b"x")), sent + 1))
        }))
    }

    async fn read(body: Body, silence: Duration, total: Duration) -> ServiceResult<Bytes> {
        tokio::time::timeout(
            Duration::from_secs(20),
            read_paced_body(&HeaderMap::new(), body, 4, silence, total),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_failed_table_load_names_the_table_only_without_a_correlation() {
        let mut problem = ServiceError::new("Sales", 422, "EXTERNAL_SOURCE_CHANGED");
        let hidden = axum::body::to_bytes(failure(problem.clone()).into_body(), 4096)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&hidden).contains("Sales"));
        problem.correlation_id.clear();
        let named = axum::body::to_bytes(failure(problem).into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&named).unwrap(),
            json!({"error":"EXTERNAL_SOURCE_CHANGED","detail":"Sales"})
        );
    }

    #[tokio::test]
    async fn a_silent_body_ends_before_its_total_time() {
        let silent = Body::from_stream(stream::pending::<io::Result<Bytes>>());
        let refused = read(silent, SHORT, LONG).await.unwrap_err();
        assert_eq!(
            (refused.status, refused.code.as_str()),
            (408, "REQUEST_TIMEOUT")
        );
    }

    #[tokio::test]
    async fn a_dripping_body_ends_at_its_total_time() {
        let refused = read(dripping(4, SHORT), LONG, SHORT * 2).await.unwrap_err();
        assert_eq!(
            (refused.status, refused.code.as_str()),
            (408, "REQUEST_TIMEOUT")
        );
    }

    #[tokio::test]
    async fn a_slow_body_is_read_whole_within_the_limit() {
        let pause = Duration::from_millis(5);
        assert_eq!(read(dripping(4, pause), LONG, LONG).await.unwrap(), "xxxx");
        let refused = read(dripping(5, pause), LONG, LONG).await.unwrap_err();
        assert_eq!(refused.status, 413);
        let broken = Body::from_stream(stream::iter([
            Ok(Bytes::from_static(b"x")),
            Err(io::Error::other("closed")),
        ]));
        assert_eq!(read(broken, LONG, LONG).await.unwrap_err().status, 400);
    }
}
