use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::body::Body;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder as AutoConnBuilder;
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use serde_json::json;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tower_service::Service as TowerService;
use url::Url;

use crate::client::{BackendClient, HttpAuthError};
use crate::config::HttpServerConfig;
use crate::service::{DataVizMcpService, VerifiedBearerToken};

const MAX_INBOUND_HEADERS: usize = 128;
const MAX_BEARER_TOKEN_BYTES: usize = 65_536;

type HttpResponse = Response<BoxBody<Bytes, Infallible>>;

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

#[derive(Clone)]
struct HttpMcpRouter(Arc<HttpRouterState>);

impl<B> TowerService<Request<B>> for HttpMcpRouter
where
    B: Body + Send + 'static,
    B::Data: Send,
    B::Error: std::fmt::Display + Send + Sync,
{
    type Response = HttpResponse;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<B>) -> Self::Future {
        let state = Arc::clone(&self.0);
        Box::pin(async move { Ok(handle_http_request(state, req).await) })
    }
}

pub async fn start_http_server(
    config: HttpServerConfig,
    shutdown: CancellationToken,
) -> Result<HttpServerHandle, String> {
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
        .with_cancellation_token(shutdown.clone());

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
        let connections = Arc::new(Semaphore::new(state.config.max_concurrent_requests * 2));
        let mut builder = AutoConnBuilder::new(TokioExecutor::new());
        builder
            .http1()
            .timer(TokioTimer::new())
            .header_read_timeout(state.config.header_timeout)
            .max_headers(MAX_INBOUND_HEADERS)
            .keep_alive(true);
        builder.http2().timer(TokioTimer::new());

        let graceful = GracefulShutdown::new();
        let router = HttpMcpRouter(Arc::clone(&state));

        loop {
            let stream = tokio::select! {
                _ = ct.cancelled() => break,
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _)) => stream,
                        Err(_) => continue,
                    }
                }
            };
            let Ok(connection_permit) = connections.clone().try_acquire_owned() else {
                drop(stream);
                continue;
            };
            let hyper_svc = TowerToHyperService::new(router.clone());
            let conn =
                builder.serve_connection_with_upgrades(TokioIo::new(Box::pin(stream)), hyper_svc);
            let fut = graceful.watch(conn.into_owned());
            tokio::spawn(async move {
                let _connection_permit = connection_permit;
                let _ = fut.await;
            });
        }

        let drain_timeout = state.config.timeout.saturating_add(Duration::from_secs(2));
        let _ = tokio::time::timeout(drain_timeout, graceful.shutdown()).await;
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

async fn handle_http_request<B>(state: Arc<HttpRouterState>, mut req: Request<B>) -> HttpResponse
where
    B: Body + Send + 'static,
    B::Error: std::fmt::Display,
{
    let Ok(_permit) = state.semaphore.clone().try_acquire_owned() else {
        return json_error(StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED", &[]);
    };

    if req.headers().len() > MAX_INBOUND_HEADERS {
        return json_error(StatusCode::BAD_REQUEST, "INVALID_REQUEST", &[]);
    }

    if let Err(resp) = validate_host_and_origin(&req, &state.config) {
        return *resp;
    }

    if req.uri().path() != state.config.path {
        return json_error(StatusCode::NOT_FOUND, "NOT_FOUND", &[]);
    }

    if let Err(resp) = validate_content_length(req.headers(), state.config.max_request_body_bytes) {
        return *resp;
    }

    let token = match extract_bearer_token(req.headers()) {
        Ok(tok) => tok,
        Err(resp) => return *resp,
    };

    match state.auth_client.verify_http_token(&token).await {
        Ok(()) => {
            req.extensions_mut().insert(VerifiedBearerToken::new(token));
        }
        Err(HttpAuthError::InvalidToken) => {
            return json_error(
                StatusCode::UNAUTHORIZED,
                "OIDC_TOKEN_INVALID",
                &[(header::WWW_AUTHENTICATE, "Bearer")],
            );
        }
        Err(HttpAuthError::AccessDenied) => {
            return json_error(StatusCode::FORBIDDEN, "ACCESS_DENIED", &[]);
        }
        Err(HttpAuthError::RateLimited(retry_after)) => {
            if let Some(secs) = retry_after {
                return json_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "RATE_LIMITED",
                    &[(header::RETRY_AFTER, &secs)],
                );
            }
            return json_error(StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED", &[]);
        }
        Err(HttpAuthError::ServiceUnavailable) => {
            return json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "AUTH_SERVICE_UNAVAILABLE",
                &[],
            );
        }
    }

    match tokio::time::timeout(state.config.timeout, state.rmcp_service.handle(req)).await {
        Ok(resp) => with_security_headers(resp),
        Err(_) => json_error(StatusCode::GATEWAY_TIMEOUT, "REQUEST_TIMEOUT", &[]),
    }
}

fn boxed_json_error(
    status: StatusCode,
    code: &str,
    extra_headers: &[(header::HeaderName, &str)],
) -> Box<HttpResponse> {
    Box::new(json_error(status, code, extra_headers))
}

fn validate_host_and_origin<B>(
    req: &Request<B>,
    config: &HttpServerConfig,
) -> Result<(), Box<HttpResponse>> {
    let host_headers: Vec<_> = req.headers().get_all(header::HOST).iter().collect();
    if host_headers.len() > 1 {
        return Err(boxed_json_error(
            StatusCode::BAD_REQUEST,
            "INVALID_HOST",
            &[],
        ));
    }
    let host_authority = if let Some(raw_host) = host_headers.first() {
        let host_str = raw_host
            .to_str()
            .map_err(|_| boxed_json_error(StatusCode::BAD_REQUEST, "INVALID_HOST", &[]))?;
        let authority: http::uri::Authority = host_str
            .parse()
            .map_err(|_| boxed_json_error(StatusCode::BAD_REQUEST, "INVALID_HOST", &[]))?;
        (normalize_host(authority.host()), authority.port_u16())
    } else if let Some(authority) = req.uri().authority() {
        (normalize_host(authority.host()), authority.port_u16())
    } else {
        return Err(boxed_json_error(
            StatusCode::BAD_REQUEST,
            "INVALID_HOST",
            &[],
        ));
    };

    if !host_allowed(&host_authority.0, host_authority.1, &config.allowed_hosts) {
        return Err(boxed_json_error(
            StatusCode::FORBIDDEN,
            "HOST_NOT_ALLOWED",
            &[],
        ));
    }

    let origin_headers: Vec<_> = req.headers().get_all(header::ORIGIN).iter().collect();
    if origin_headers.len() > 1 {
        return Err(boxed_json_error(
            StatusCode::FORBIDDEN,
            "ORIGIN_NOT_ALLOWED",
            &[],
        ));
    }
    if let Some(raw_origin) = origin_headers.first() {
        if config.allowed_origins.is_empty() {
            return Err(boxed_json_error(
                StatusCode::FORBIDDEN,
                "ORIGIN_NOT_ALLOWED",
                &[],
            ));
        }
        let origin_str = raw_origin
            .to_str()
            .map_err(|_| boxed_json_error(StatusCode::FORBIDDEN, "ORIGIN_NOT_ALLOWED", &[]))?;
        if !origin_allowed(origin_str, &config.allowed_origins) {
            return Err(boxed_json_error(
                StatusCode::FORBIDDEN,
                "ORIGIN_NOT_ALLOWED",
                &[],
            ));
        }
    }
    Ok(())
}

fn validate_content_length(headers: &HeaderMap, max_bytes: usize) -> Result<(), Box<HttpResponse>> {
    let values: Vec<_> = headers.get_all(header::CONTENT_LENGTH).iter().collect();
    if values.len() > 1 {
        return Err(boxed_json_error(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            &[],
        ));
    }
    if let Some(raw) = values.first() {
        let parsed = raw
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or_else(|| boxed_json_error(StatusCode::BAD_REQUEST, "INVALID_REQUEST", &[]))?;
        if parsed > max_bytes as u64 {
            return Err(boxed_json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "PAYLOAD_TOO_LARGE",
                &[],
            ));
        }
    }
    Ok(())
}

fn extract_bearer_token(headers: &HeaderMap) -> Result<String, Box<HttpResponse>> {
    let auth_headers: Vec<_> = headers.get_all(header::AUTHORIZATION).iter().collect();
    if auth_headers.len() != 1 {
        return Err(boxed_json_error(
            StatusCode::UNAUTHORIZED,
            "OIDC_TOKEN_INVALID",
            &[(header::WWW_AUTHENTICATE, "Bearer")],
        ));
    }
    let raw = auth_headers[0].to_str().map_err(|_| {
        boxed_json_error(
            StatusCode::UNAUTHORIZED,
            "OIDC_TOKEN_INVALID",
            &[(header::WWW_AUTHENTICATE, "Bearer")],
        )
    })?;
    let Some((scheme, token)) = raw.split_once(' ') else {
        return Err(boxed_json_error(
            StatusCode::UNAUTHORIZED,
            "OIDC_TOKEN_INVALID",
            &[(header::WWW_AUTHENTICATE, "Bearer")],
        ));
    };
    if !scheme.eq_ignore_ascii_case("bearer")
        || token.is_empty()
        || token.len() > MAX_BEARER_TOKEN_BYTES
        || token.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return Err(boxed_json_error(
            StatusCode::UNAUTHORIZED,
            "OIDC_TOKEN_INVALID",
            &[(header::WWW_AUTHENTICATE, "Bearer")],
        ));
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

fn json_error(
    status: StatusCode,
    code: &str,
    extra_headers: &[(header::HeaderName, &str)],
) -> HttpResponse {
    let payload = json!({ "error": code }).to_string();
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json");
    for (name, val) in extra_headers {
        if let Ok(hv) = HeaderValue::from_str(val) {
            builder = builder.header(name.clone(), hv);
        }
    }
    let resp = builder
        .body(Full::new(Bytes::from(payload)).boxed())
        .expect("valid json error response");
    with_security_headers(resp)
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
