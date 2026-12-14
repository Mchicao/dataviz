use reqwest::redirect::Policy;
use reqwest::{Client, Method, StatusCode};
use serde_json::Value;
use std::time::Duration;
use url::Url;

use crate::config::{HttpServerConfig, ServiceConfig};
use crate::safety::{ToolFailure, assert_output_safe};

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

    pub fn from_service_config(config: &ServiceConfig) -> Result<Self, String> {
        Self::new(
            config.service_url.clone(),
            config.timeout,
            config.max_upstream_bytes,
        )
    }

    pub fn from_http_config(config: &HttpServerConfig) -> Result<Self, String> {
        Self::new(
            config.service_url.clone(),
            config.timeout,
            config.max_upstream_bytes,
        )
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
        let (status, parsed) = self
            .request_raw(token, method, segments, query, body)
            .await?;
        if status.is_success() {
            let val = parsed.ok_or_else(|| {
                ToolFailure::new(
                    "MCP_INTERNAL_ERROR",
                    "Backend returned an invalid JSON payload.",
                )
            })?;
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
        let (status, _) = self.request_raw(token, method, segments, &[], None).await?;
        Ok(status)
    }

    async fn request_raw(
        &self,
        token: &str,
        method: Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<(StatusCode, Option<Value>), ToolFailure> {
        let url = self.build_url(segments, query)?;
        let mut req = self
            .http
            .request(method, url)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(payload) = body {
            req = req.json(payload);
        }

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

fn map_http_error(status: StatusCode, body: Option<&Value>) -> ToolFailure {
    let upstream_code = body
        .and_then(|v| v.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("");
    match status {
        StatusCode::UNAUTHORIZED => ToolFailure::new(
            "MCP_AUTH_EXPIRED",
            "Authentication has expired or was rejected.",
        ),
        StatusCode::FORBIDDEN => ToolFailure::new("MCP_ACCESS_DENIED", "Access denied."),
        StatusCode::NOT_FOUND => {
            ToolFailure::new("MCP_RESOURCE_UNAVAILABLE", "Resource is not available.")
        }
        StatusCode::CONFLICT => {
            if upstream_code == "AUTHORING_VERSION_INVALID" {
                ToolFailure::new(
                    "AUTHORING_VERSION_INVALID",
                    "The requested version has no valid canonical snapshot.",
                )
            } else {
                ToolFailure::new(
                    "MCP_STATE_CONFLICT",
                    "The request conflicts with the current durable state.",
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
        StatusCode::BAD_REQUEST => {
            ToolFailure::new("MCP_INVALID_ARGUMENT", "Invalid tool arguments.")
        }
        StatusCode::SERVICE_UNAVAILABLE => match upstream_code {
            "ANALYSIS_UNAVAILABLE" => {
                ToolFailure::new("MCP_ANALYSIS_UNAVAILABLE", "Analysis is not configured.")
            }
            "ANALYSIS_AGENT_UNAVAILABLE" => {
                ToolFailure::new("MCP_AGENT_UNAVAILABLE", "Analysis agent is not configured.")
            }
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
        _ => ToolFailure::new("MCP_INTERNAL_ERROR", "The MCP tool backend request failed."),
    }
}
