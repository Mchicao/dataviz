use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited, combinators::BoxBody};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder as AutoConnBuilder;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use serde_json::json;
use std::convert::Infallible;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::client::{BackendClient, HttpAuthError};
use crate::config::HttpServerConfig;
use crate::service::{DataVizMcpService, VerifiedBearerToken};

const MAX_INBOUND_HEADERS: usize = 128;
const MAX_BEARER_TOKEN_BYTES: usize = 65_536;
const ACCEPT_RETRY_PAUSE: Duration = Duration::from_millis(100);

type HttpResponse = Response<BoxBody<Bytes, Infallible>>;
type Rejection = (StatusCode, &'static str);

const INVALID_HOST: Rejection = (StatusCode::BAD_REQUEST, "INVALID_HOST");
const HOST_NOT_ALLOWED: Rejection = (StatusCode::FORBIDDEN, "HOST_NOT_ALLOWED");
const ORIGIN_NOT_ALLOWED: Rejection = (StatusCode::FORBIDDEN, "ORIGIN_NOT_ALLOWED");
const INVALID_REQUEST: Rejection = (StatusCode::BAD_REQUEST, "INVALID_REQUEST");
const INVALID_TOKEN: Rejection = (StatusCode::UNAUTHORIZED, "OIDC_TOKEN_INVALID");
const PAYLOAD_TOO_LARGE: Rejection = (StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE");
const RATE_LIMITED: Rejection = (StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED");
const REQUEST_TIMEOUT: Rejection = (StatusCode::GATEWAY_TIMEOUT, "REQUEST_TIMEOUT");

pub struct HttpServerHandle {
    local_addr: SocketAddr,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl HttpServerHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub async fn shutdown(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
    }
}

struct HttpRouterState {
    config: Arc<HttpServerConfig>,
    auth_client: BackendClient,
    rmcp_service: Arc<StreamableHttpService<DataVizMcpService, NeverSessionManager>>,
    semaphore: Arc<Semaphore>,
}

struct RunningRequest(Arc<watch::Sender<usize>>);

impl RunningRequest {
    fn start(running: &Arc<watch::Sender<usize>>) -> Self {
        running.send_modify(|count| *count += 1);
        Self(Arc::clone(running))
    }
}

impl Drop for RunningRequest {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

async fn without_requests_for(running: &watch::Sender<usize>, limit: Duration) {
    let mut changes = running.subscribe();
    loop {
        drop(changes.wait_for(|count| *count == 0).await);
        if tokio::time::timeout(limit, changes.changed())
            .await
            .is_err()
        {
            return;
        }
    }
}

pub async fn start_http_server(
    config: HttpServerConfig,
    shutdown: CancellationToken,
) -> Result<HttpServerHandle, String> {
    let requests = CancellationToken::new();
    let mcp_service = DataVizMcpService::for_http(&config)?;
    let auth_client = mcp_service.client().clone();
    let rmcp_config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_sse_retry(None)
        .with_allowed_hosts(config.allowed_hosts.clone())
        .with_allowed_origins(config.allowed_origins.clone())
        .enforce_origin_validation()
        .with_max_request_body_bytes(config.max_request_body_bytes)
        .with_cancellation_token(requests.clone());

    let rmcp_service = Arc::new(StreamableHttpService::new(
        move || Ok(mcp_service.clone()),
        Arc::new(NeverSessionManager::default()),
        rmcp_config,
    ));

    let listener = TcpListener::bind(config.bind_addr)
        .await
        .map_err(|_| "Failed to bind HTTP MCP listener".to_string())?;
    let local_addr = listener
        .local_addr()
        .map_err(|_| "Failed to determine HTTP MCP listener address".to_string())?;

    let state = Arc::new(HttpRouterState {
        semaphore: Arc::new(Semaphore::new(config.max_concurrent_requests)),
        config: Arc::new(config),
        auth_client,
        rmcp_service,
    });

    let ct = shutdown.clone();
    let task = tokio::spawn(async move {
        let max_connections = state.config.max_concurrent_requests * 2;
        let connections = Arc::new(Semaphore::new(max_connections));
        let mut builder = AutoConnBuilder::new(TokioExecutor::new());
        builder
            .http1()
            .timer(TokioTimer::new())
            .header_read_timeout(state.config.header_timeout)
            .max_headers(MAX_INBOUND_HEADERS)
            .keep_alive(true);
        builder.http2().timer(TokioTimer::new());

        loop {
            let stream = tokio::select! {
                _ = ct.cancelled() => break,
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _)) => stream,
                        Err(error) => {
                            if !matches!(
                                error.kind(),
                                ErrorKind::ConnectionAborted
                                    | ErrorKind::ConnectionRefused
                                    | ErrorKind::ConnectionReset
                            ) {
                                tokio::time::sleep(ACCEPT_RETRY_PAUSE).await;
                            }
                            continue;
                        }
                    }
                }
            };
            let Ok(connection_permit) = connections.clone().try_acquire_owned() else {
                drop(stream);
                continue;
            };
            let running = Arc::new(watch::Sender::new(0));
            let service = service_fn({
                let state = Arc::clone(&state);
                let running = Arc::clone(&running);
                move |req| {
                    let state = Arc::clone(&state);
                    let request = RunningRequest::start(&running);
                    async move {
                        let _request = request;
                        let response = handle_http_request(state, req).await;
                        Ok::<_, Infallible>(response.unwrap_or_else(rejected))
                    }
                }
            });
            let conn = builder
                .serve_connection_with_upgrades(TokioIo::new(Box::pin(stream)), service)
                .into_owned();
            let ct = ct.clone();
            let idle_timeout = state.config.header_timeout;
            let close_timeout = state.config.timeout;
            tokio::spawn(async move {
                let _connection_permit = connection_permit;
                tokio::pin!(conn);
                tokio::select! {
                    _ = conn.as_mut() => return,
                    () = ct.cancelled() => {}
                    () = without_requests_for(&running, idle_timeout) => {}
                }
                conn.as_mut().graceful_shutdown();
                tokio::select! {
                    _ = conn => {}
                    () = without_requests_for(&running, close_timeout) => {}
                }
            });
        }

        let drain_timeout = state.config.timeout.saturating_add(Duration::from_secs(2));
        let drained = connections.acquire_many(max_connections as u32);
        let _ = tokio::time::timeout(drain_timeout, drained).await;
        requests.cancel();
    });

    Ok(HttpServerHandle {
        local_addr,
        shutdown,
        task,
    })
}

pub async fn run_http_server(config: HttpServerConfig) -> Result<(), String> {
    let shutdown = CancellationToken::new();
    let handle = start_http_server(config, shutdown.clone()).await?;
    wait_for_shutdown_signal().await;
    handle.shutdown().await;
    Ok(())
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn handle_http_request(
    state: Arc<HttpRouterState>,
    req: Request<Incoming>,
) -> Result<HttpResponse, Rejection> {
    let Ok(_permit) = state.semaphore.clone().try_acquire_owned() else {
        return Err(RATE_LIMITED);
    };

    if req.headers().len() > MAX_INBOUND_HEADERS {
        return Err(INVALID_REQUEST);
    }
    validate_host_and_origin(&req, &state.config)?;
    if req.uri().path() != state.config.path {
        return Err((StatusCode::NOT_FOUND, "NOT_FOUND"));
    }
    validate_content_length(req.headers(), state.config.max_request_body_bytes)?;
    let token = extract_bearer_token(req.headers())?;

    match state.auth_client.verify_http_token(&token).await {
        Ok(()) => {}
        Err(HttpAuthError::InvalidToken) => return Err(INVALID_TOKEN),
        Err(HttpAuthError::AccessDenied) => return Err((StatusCode::FORBIDDEN, "ACCESS_DENIED")),
        Err(HttpAuthError::RateLimited(retry_after)) => {
            let mut response = rejected(RATE_LIMITED);
            if let Some(seconds) = retry_after.and_then(|value| value.parse().ok()) {
                response.headers_mut().insert(header::RETRY_AFTER, seconds);
            }
            return Ok(response);
        }
        Err(HttpAuthError::ServiceUnavailable) => {
            return Err((StatusCode::SERVICE_UNAVAILABLE, "AUTH_SERVICE_UNAVAILABLE"));
        }
    }

    let (parts, body) = req.into_parts();
    let body = Limited::new(body, state.config.max_request_body_bytes).collect();
    let body = match tokio::time::timeout(state.config.timeout, body).await {
        Ok(Ok(body)) => Full::new(body.to_bytes()),
        Ok(Err(error)) if error.is::<LengthLimitError>() => {
            return Err(PAYLOAD_TOO_LARGE);
        }
        Ok(Err(_)) => return Err(INVALID_REQUEST),
        Err(_) => return Err(REQUEST_TIMEOUT),
    };
    let mut req = Request::from_parts(parts, body);
    req.extensions_mut().insert(VerifiedBearerToken::new(token));

    let deadline = state
        .config
        .timeout
        .max(crate::tasks::MAX_LOAD)
        .saturating_add(Duration::from_secs(5));
    let response = tokio::time::timeout(deadline, state.rmcp_service.handle(req))
        .await
        .map_err(|_| REQUEST_TIMEOUT)?;
    Ok(with_security_headers(response))
}

fn validate_host_and_origin<B>(
    req: &Request<B>,
    config: &HttpServerConfig,
) -> Result<(), Rejection> {
    let host_headers: Vec<_> = req.headers().get_all(header::HOST).iter().collect();
    if host_headers.len() > 1 {
        return Err(INVALID_HOST);
    }
    let (host, port) = if let Some(raw_host) = host_headers.first() {
        let authority: http::uri::Authority = raw_host
            .to_str()
            .ok()
            .and_then(|host| host.parse().ok())
            .ok_or(INVALID_HOST)?;
        (normalize_host(authority.host()), authority.port_u16())
    } else {
        let authority = req.uri().authority().ok_or(INVALID_HOST)?;
        (normalize_host(authority.host()), authority.port_u16())
    };
    if !host_allowed(&host, port, &config.allowed_hosts) {
        return Err(HOST_NOT_ALLOWED);
    }

    let origin_headers: Vec<_> = req.headers().get_all(header::ORIGIN).iter().collect();
    let allowed = match origin_headers[..] {
        [] => true,
        [origin] => origin
            .to_str()
            .is_ok_and(|origin| origin_allowed(origin, &config.allowed_origins)),
        _ => false,
    };
    if !allowed {
        return Err(ORIGIN_NOT_ALLOWED);
    }
    Ok(())
}

fn validate_content_length(headers: &HeaderMap, max_bytes: usize) -> Result<(), Rejection> {
    let values: Vec<_> = headers.get_all(header::CONTENT_LENGTH).iter().collect();
    if values.len() > 1 {
        return Err(INVALID_REQUEST);
    }
    if let Some(raw) = values.first() {
        let parsed = raw
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or(INVALID_REQUEST)?;
        if parsed > max_bytes as u64 {
            return Err(PAYLOAD_TOO_LARGE);
        }
    }
    Ok(())
}

fn extract_bearer_token(headers: &HeaderMap) -> Result<String, Rejection> {
    let auth_headers: Vec<_> = headers.get_all(header::AUTHORIZATION).iter().collect();
    if auth_headers.len() != 1 {
        return Err(INVALID_TOKEN);
    }
    let (scheme, token) = auth_headers[0]
        .to_str()
        .ok()
        .and_then(|raw| raw.split_once(' '))
        .ok_or(INVALID_TOKEN)?;
    if !scheme.eq_ignore_ascii_case("bearer")
        || token.is_empty()
        || token.len() > MAX_BEARER_TOKEN_BYTES
        || token.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return Err(INVALID_TOKEN);
    }
    Ok(token.to_string())
}

fn normalize_host(host: &str) -> String {
    host.trim_matches('[')
        .trim_matches(']')
        .to_ascii_lowercase()
}

fn host_allowed(host: &str, port: Option<u16>, allowed_hosts: &[String]) -> bool {
    allowed_hosts.iter().any(|entry| {
        if let Ok(auth) = entry.parse::<http::uri::Authority>() {
            let allowed_host = normalize_host(auth.host());
            if allowed_host != host {
                return false;
            }
            match auth.port_u16() {
                Some(expected_port) => port == Some(expected_port),
                None => true,
            }
        } else {
            false
        }
    })
}

fn origin_allowed(origin_raw: &str, allowed_origins: &[String]) -> bool {
    let trimmed = origin_raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.eq_ignore_ascii_case("null") {
        return allowed_origins
            .iter()
            .any(|o| o.eq_ignore_ascii_case("null"));
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "" | "/")
    {
        return false;
    }
    let Some(host_str) = parsed.host_str() else {
        return false;
    };
    let req_host = normalize_host(host_str);
    let req_port = parsed.port_or_known_default();
    allowed_origins.iter().any(|entry| {
        if entry.eq_ignore_ascii_case("null") {
            return false;
        }
        let Ok(allowed) = Url::parse(entry) else {
            return false;
        };
        let Some(allowed_host) = allowed.host_str() else {
            return false;
        };
        allowed.scheme().eq_ignore_ascii_case(parsed.scheme())
            && normalize_host(allowed_host) == req_host
            && allowed.port_or_known_default() == req_port
    })
}

fn rejected((status, code): Rejection) -> HttpResponse {
    let payload = json!({ "error": code }).to_string();
    let mut response = Response::new(Full::new(Bytes::from(payload)).boxed());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if status == StatusCode::UNAUTHORIZED {
        headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    with_security_headers(response)
}

fn with_security_headers(mut resp: HttpResponse) -> HttpResponse {
    let headers = resp.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(header::VARY, HeaderValue::from_static("Authorization"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.remove("mcp-session-id");
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_connection_is_idle_only_without_running_requests() {
        let running = Arc::new(watch::Sender::new(0));
        let request = RunningRequest::start(&running);
        let brief = Duration::from_millis(1);
        let busy = without_requests_for(&running, brief);
        assert!(tokio::time::timeout(brief * 20, busy).await.is_err());
        drop(request);
        let idle = without_requests_for(&running, brief);
        assert!(
            tokio::time::timeout(Duration::from_secs(10), idle)
                .await
                .is_ok()
        );
    }
}
