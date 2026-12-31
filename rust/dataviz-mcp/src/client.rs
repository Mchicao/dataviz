use reqwest::redirect::Policy;
use reqwest::{Client, Method, StatusCode};
use serde_json::Value;
use std::time::Duration;
use url::Url;

use crate::safety::{
    ToolFailure, assert_output_safe, contains_sensitive_text, redact_secret_descriptions,
};

const MAX_AUTH_PROBE_BYTES: usize = 65_536;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpAuthError {
    InvalidToken,
    AccessDenied,
    RateLimited(Option<String>),
    ServiceUnavailable,
}

#[derive(Clone)]
pub struct BackendClient {
    http: Client,
    base_url: Url,
    timeout: Duration,
    max_upstream_bytes: usize,
}

impl BackendClient {
    pub fn new(
        base_url: Url,
        timeout: Duration,
        max_upstream_bytes: usize,
    ) -> Result<Self, String> {
        let connect_timeout = timeout.min(Duration::from_secs(5));
        let http = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .timeout(timeout)
            .connect_timeout(connect_timeout)
            .build()
            .map_err(|_| "Failed to initialize HTTP backend client".to_string())?;
        Ok(Self {
            http,
            base_url,
            timeout,
            max_upstream_bytes,
        })
    }

    pub(crate) fn timeout(&self) -> Duration {
        self.timeout
    }

    pub(crate) fn with_timeout(&self, timeout: Duration) -> Self {
        Self {
            timeout: self.timeout.max(timeout),
            ..self.clone()
        }
    }

    fn build_url(&self, segments: &[&str], query: &[(&str, &str)]) -> Result<Url, ToolFailure> {
        let mut url = self.base_url.clone();
        if !segments.is_empty() {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| ToolFailure::new("MCP_INTERNAL_ERROR", "Invalid backend base URL."))?;
            path.pop_if_empty();
            for segment in segments {
                path.push(segment);
            }
        }
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }
        Ok(url)
    }

    pub async fn verify_http_token(&self, token: &str) -> Result<(), HttpAuthError> {
        let url = self
            .build_url(&["api", "connectors"], &[])
            .map_err(|_| HttpAuthError::ServiceUnavailable)?;
        let req = self
            .http
            .request(Method::GET, url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json");
        let limit = self.max_upstream_bytes.min(MAX_AUTH_PROBE_BYTES);
        let fut = async {
            let mut resp = req
                .send()
                .await
                .map_err(|_| HttpAuthError::ServiceUnavailable)?;
            let status = resp.status();
            if status.is_redirection() {
                return Err(HttpAuthError::ServiceUnavailable);
            }
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(sanitize_retry_after);
            let mut total = 0usize;
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|_| HttpAuthError::ServiceUnavailable)?
            {
                total = total.saturating_add(chunk.len());
                if total > limit {
                    return Err(HttpAuthError::ServiceUnavailable);
                }
            }
            match status {
                StatusCode::OK => Ok(()),
                StatusCode::UNAUTHORIZED => Err(HttpAuthError::InvalidToken),
                StatusCode::FORBIDDEN => Err(HttpAuthError::AccessDenied),
                StatusCode::TOO_MANY_REQUESTS => Err(HttpAuthError::RateLimited(retry_after)),
                _ => Err(HttpAuthError::ServiceUnavailable),
            }
        };
        tokio::time::timeout(self.timeout, fut)
            .await
            .map_err(|_| HttpAuthError::ServiceUnavailable)?
    }

    pub async fn request_json(
        &self,
        token: &str,
        method: Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Value, ToolFailure> {
        let response = self
            .request_raw(token, method, segments, query, body.into(), None)
            .await?;
        Self::checked(response, token)
    }

    pub(crate) async fn get_projected(
        &self,
        token: &str,
        segments: &[&str],
        query: &[(&str, &str)],
        project: impl FnOnce(&Value) -> Result<Value, ToolFailure> + Send,
    ) -> Result<Value, ToolFailure> {
        let (status, parsed) = self
            .request_raw(token, Method::GET, segments, query, Payload::Empty, None)
            .await?;
        if !status.is_success() {
            return Err(map_http_error(status, parsed.as_ref()));
        }
        let projected = parsed.as_ref().map(project).transpose()?;
        Self::checked((status, projected), token)
    }

    pub(crate) async fn upload(
        &self,
        token: &str,
        segments: &[&str],
        name: &str,
        bytes: Vec<u8>,
        key: &str,
    ) -> Result<Value, ToolFailure> {
        self.submit_payload(
            token,
            segments,
            &[("name", name)],
            Payload::File(bytes),
            key,
        )
        .await
    }

    pub(crate) async fn submit_empty(
        &self,
        token: &str,
        segments: &[&str],
        generation: Option<i64>,
        key: &str,
    ) -> Result<Value, ToolFailure> {
        self.submit_payload(
            token,
            segments,
            &[],
            generation.map_or(Payload::Empty, Payload::Conditional),
            key,
        )
        .await
    }

    pub(crate) async fn submit(
        &self,
        token: &str,
        segments: &[&str],
        body: &Value,
        key: &str,
    ) -> Result<Value, ToolFailure> {
        self.submit_payload(token, segments, &[], Payload::Json(body), key)
            .await
    }

    pub(crate) async fn bind_csv(
        &self,
        token: &str,
        project: &str,
        query: &[(&str, &str)],
        csv: &str,
        key: &str,
    ) -> Result<Value, ToolFailure> {
        self.submit_payload(
            token,
            &["api", "projects", project, "tabular-sources", "bind"],
            query,
            Payload::Csv(csv),
            key,
        )
        .await
    }

    async fn submit_payload(
        &self,
        token: &str,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Payload<'_>,
        key: &str,
    ) -> Result<Value, ToolFailure> {
        if key.trim() != key
            || key.is_empty()
            || key.len() > 255
            || !key.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(ToolFailure::invalid_argument(
                "Expected a printable idempotency key without spaces.",
            ));
        }
        let response = self
            .request_raw(token, Method::POST, segments, query, body, Some(key))
            .await?;
        Self::checked(response, token)
    }

    fn checked(
        (status, parsed): (StatusCode, Option<Value>),
        token: &str,
    ) -> Result<Value, ToolFailure> {
        if status.is_success() {
            let mut val = parsed.ok_or_else(|| {
                ToolFailure::new(
                    "MCP_INTERNAL_ERROR",
                    "Backend returned an invalid JSON payload.",
                )
            })?;
            redact_secret_descriptions(&mut val, Some(token));
            assert_output_safe(&val, Some(token))?;
            return Ok(val);
        }
        Err(map_http_error(status, parsed.as_ref()))
    }

    pub async fn probe_status(
        &self,
        token: &str,
        method: Method,
        segments: &[&str],
    ) -> Result<StatusCode, ToolFailure> {
        let (status, _) = self
            .request_raw(token, method, segments, &[], Payload::Empty, None)
            .await?;
        Ok(status)
    }

    async fn request_raw(
        &self,
        token: &str,
        method: Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Payload<'_>,
        idempotency_key: Option<&str>,
    ) -> Result<(StatusCode, Option<Value>), ToolFailure> {
        let url = self.build_url(segments, query)?;
        let mut req = self
            .http
            .request(method, url)
            .timeout(self.timeout)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(key) = idempotency_key {
            req = req.header("Idempotency-Key", key);
        }
        req = match body {
            Payload::Empty => req,
            Payload::Conditional(generation) => {
                req.header(reqwest::header::IF_MATCH, format!("\"{generation}\""))
            }
            Payload::Json(value) => req.json(value),
            Payload::Csv(csv) => req
                .header(reqwest::header::CONTENT_TYPE, "text/csv")
                .body(csv.to_owned()),
            Payload::File(bytes) => req
                .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                .body(bytes),
        };

        let fut = async {
            let mut resp = req.send().await.map_err(map_reqwest_error)?;
            let status = resp.status();
            if status.is_redirection() {
                return Err(ToolFailure::new(
                    "MCP_SERVICE_UNAVAILABLE",
                    "Backend returned a prohibited redirect.",
                ));
            }
            if let Some(len) = resp.content_length()
                && len > self.max_upstream_bytes as u64
            {
                return Err(ToolFailure::new(
                    "MCP_RESPONSE_TOO_LARGE",
                    "Backend response exceeded byte budget.",
                ));
            }
            let mut buf = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(map_reqwest_error)? {
                if buf.len().saturating_add(chunk.len()) > self.max_upstream_bytes {
                    return Err(ToolFailure::new(
                        "MCP_RESPONSE_TOO_LARGE",
                        "Backend response exceeded byte budget.",
                    ));
                }
                buf.extend_from_slice(&chunk);
            }
            let parsed = if buf.is_empty() {
                None
            } else {
                serde_json::from_slice::<Value>(&buf).ok()
            };
            Ok((status, parsed))
        };

        tokio::time::timeout(self.timeout, fut)
            .await
            .map_err(|_| ToolFailure::new("MCP_TIMEOUT", "Backend request timed out."))?
    }
}

enum Payload<'a> {
    Empty,
    Conditional(i64),
    Json(&'a Value),
    Csv(&'a str),
    File(Vec<u8>),
}

impl<'a> From<Option<&'a Value>> for Payload<'a> {
    fn from(body: Option<&'a Value>) -> Self {
        body.map_or(Self::Empty, Self::Json)
    }
}

fn sanitize_retry_after(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Ok(seconds) = trimmed.parse::<u64>()
        && seconds <= 3_600
    {
        return Some(seconds.to_string());
    }
    None
}

fn map_reqwest_error(err: reqwest::Error) -> ToolFailure {
    if err.is_timeout() {
        return ToolFailure::new("MCP_TIMEOUT", "Backend request timed out.");
    }
    if err.is_connect() {
        return ToolFailure::new("MCP_SERVICE_UNAVAILABLE", "Backend service is unreachable.");
    }
    ToolFailure::new(
        "MCP_SERVICE_UNAVAILABLE",
        "Backend transport request failed.",
    )
}

fn failed_step(body: &Value) -> Option<String> {
    let step = body.get("step_index")?.as_u64()?;
    let code = body
        .get("error")?
        .as_str()
        .filter(|code| code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))?;
    let hint = if code == "conversion_failed" {
        " A value does not fit the target type; dates must be YYYY-MM-DD, so replace partial values first."
    } else if code == "invalid_step" {
        " Compare its fields with action=operations."
    } else {
        ""
    };
    let reason = body
        .get("message")
        .and_then(Value::as_str)
        .filter(|reason| !reason.is_empty() && reason.len() <= 160 && reason.is_ascii())
        .map(|reason| format!(" {reason}"))
        .unwrap_or_default();
    Some(format!("steps[{step}]: {code}.{reason}{hint}"))
}

fn safe_backend_detail(body: Option<&Value>) -> Option<String> {
    if let Some(step) = body.and_then(failed_step) {
        return Some(step);
    }
    let raw = body.and_then(|v| {
        v.get("message")
            .or_else(|| v.get("detail"))
            .and_then(Value::as_str)
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || contains_sensitive_text(trimmed)
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return None;
    }
    let clipped: String = trimmed.chars().take(480).collect();
    Some(clipped)
}

fn with_detail(mut failure: ToolFailure, body: Option<&Value>) -> ToolFailure {
    if let Some(detail) = safe_backend_detail(body) {
        failure.message = format!("{} Detail: {detail}", failure.message);
    }
    failure
}

pub(crate) fn map_http_error(status: StatusCode, body: Option<&Value>) -> ToolFailure {
    let upstream_code = body
        .and_then(|v| v.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("");
    match status {
        StatusCode::UNAUTHORIZED => ToolFailure::new(
            "MCP_AUTH_EXPIRED",
            "Authentication has expired or was rejected.",
        ),
        StatusCode::FORBIDDEN if upstream_code == "DATA_ROLE_REQUIRED" => ToolFailure::new(
            "DATA_ROLE_REQUIRED",
            "The rows are hidden because the viewer has no data role.",
        ),
        StatusCode::FORBIDDEN => ToolFailure::access_denied(),
        StatusCode::NOT_FOUND => ToolFailure::unavailable(),
        StatusCode::CONFLICT => {
            if upstream_code == "AUTHORING_VERSION_INVALID" {
                ToolFailure::new(
                    "AUTHORING_VERSION_INVALID",
                    "The requested version has no valid canonical snapshot.",
                )
            } else {
                with_detail(
                    ToolFailure::from_backend(
                        "MCP_STATE_CONFLICT",
                        "The request conflicts with the current durable state.",
                        upstream_code,
                    ),
                    body,
                )
            }
        }
        StatusCode::TOO_MANY_REQUESTS => {
            ToolFailure::new("MCP_RATE_LIMITED", "Backend request rate limit exceeded.")
        }
        StatusCode::PAYLOAD_TOO_LARGE => ToolFailure::new(
            "MCP_RESPONSE_TOO_LARGE",
            "Request or response exceeds budget.",
        ),
        StatusCode::UNSUPPORTED_MEDIA_TYPE => ToolFailure::from_backend(
            "MCP_INVALID_ARGUMENT",
            "Unsupported file type. Upload twb, twbx, pbix, pbit or zip; for CSV use manage_data_sources action=create.",
            upstream_code,
        ),
        StatusCode::BAD_REQUEST => with_detail(
            ToolFailure::from_backend(
                "MCP_INVALID_ARGUMENT",
                "The backend rejected the request. Do not retry it unchanged.",
                upstream_code,
            ),
            body,
        ),
        StatusCode::SERVICE_UNAVAILABLE => match upstream_code {
            "ANALYSIS_UNAVAILABLE" => {
                ToolFailure::new("MCP_ANALYSIS_UNAVAILABLE", "Analysis is not configured.")
            }
            "ANALYSIS_AGENT_UNAVAILABLE" => ToolFailure::new(
                "MCP_AGENT_UNAVAILABLE",
                "Analysis agent is not configured. Use analysis_context and analysis_query instead.",
            ),
            "ENTERPRISE_KNOWLEDGE_UNAVAILABLE" => ToolFailure::new(
                "MCP_KNOWLEDGE_UNAVAILABLE",
                "Knowledge search is not configured.",
            ),
            "AUTHORING_READ_UNAVAILABLE" => ToolFailure::new(
                "MCP_RESOURCE_UNAVAILABLE",
                "Bounded authoring reads are unavailable.",
            ),
            _ => ToolFailure::new(
                "MCP_SERVICE_UNAVAILABLE",
                "Backend service is temporarily unavailable.",
            ),
        },
        _ => ToolFailure::from_backend(
            "MCP_INTERNAL_ERROR",
            "The MCP tool backend request failed.",
            upstream_code,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_missing_data_role_is_told_apart_from_a_denial() {
        let told = |status: StatusCode, code: &str| {
            map_http_error(
                status,
                Some(&json!({"error":code,"message":"Role finance"})),
            )
        };
        let refused = told(StatusCode::FORBIDDEN, "DATA_ROLE_REQUIRED");
        assert_eq!(refused.code, "DATA_ROLE_REQUIRED");
        assert_eq!(
            refused.message,
            "The rows are hidden because the viewer has no data role."
        );
        for code in [
            "ACCESS_DENIED",
            "data_role_required",
            "DATA_ROLE_REQUIRED ",
            "",
        ] {
            assert_eq!(
                told(StatusCode::FORBIDDEN, code),
                ToolFailure::access_denied()
            );
        }
        assert_eq!(
            map_http_error(StatusCode::FORBIDDEN, None),
            ToolFailure::access_denied()
        );
        let elsewhere = told(StatusCode::NOT_FOUND, "DATA_ROLE_REQUIRED");
        assert_eq!(elsewhere, ToolFailure::unavailable());
    }
}
