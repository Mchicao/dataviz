use std::error::Error;
use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use dataviz_service_insight::{ModelProvider, ZaiSettings};
use http_body_util::LengthLimitError;
use serde_json::{Value, json};

use crate::proposal::{parse_request, propose};

pub const MAX_REQUEST_BYTES: usize = 256_000;

const LOCAL_ORIGIN_PREFIXES: [&str; 2] = ["http://localhost:300", "http://127.0.0.1:300"];

struct Assistant {
    settings: ZaiSettings,
    provider: Arc<dyn ModelProvider>,
}

pub fn build_router(settings: ZaiSettings, provider: Arc<dyn ModelProvider>) -> Router {
    Router::new()
        .route("/api/assistant/config", get(config))
        .route("/api/assistant/proposals", post(proposal))
        .fallback(|| async { (StatusCode::NOT_FOUND, "Not Found") })
        .method_not_allowed_fallback(|| async {
            (StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
        })
        .with_state(Arc::new(Assistant { settings, provider }))
}

async fn config(State(assistant): State<Arc<Assistant>>) -> Response {
    uncached(assistant.settings.public_config())
}

async fn proposal(State(assistant): State<Arc<Assistant>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    if !local_origin(&parts.headers) {
        return failure(403, "Origen no permitido.");
    }
    if !json_content(&parts.headers) {
        return failure(415, "Se requiere JSON.");
    }
    let raw = match to_bytes(body, MAX_REQUEST_BYTES).await {
        Ok(raw) => raw,
        Err(error)
            if error
                .source()
                .is_some_and(|source| source.is::<LengthLimitError>()) =>
        {
            return failure(413, "El contexto del dashboard supera el límite.");
        }
        Err(_) => return invalid_request(),
    };
    let Some(payload) = parse_request(&raw) else {
        return invalid_request();
    };
    match propose(&payload, &assistant.settings, assistant.provider.as_ref()).await {
        Ok(result) => uncached(result),
        Err(error) => failure(error.status, &error.message),
    }
}

fn local_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    origin.to_str().is_ok_and(|origin| {
        LOCAL_ORIGIN_PREFIXES
            .iter()
            .filter_map(|prefix| origin.strip_prefix(prefix))
            .any(|port| matches!(port.as_bytes(), [b'0'..=b'9']))
    })
}

fn json_content(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        == Some("application/json")
}

fn uncached(body: Value) -> Response {
    let mut response = Json(body).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn invalid_request() -> Response {
    failure(
        400,
        "Solicitud inválida: revisa modelo, razonamiento y contexto.",
    )
}

fn failure(status: u16, message: &str) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(json!({ "error": message }))).into_response()
}
