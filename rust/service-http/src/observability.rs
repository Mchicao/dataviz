use crate::{
    AppState,
    http::{header_value, response},
};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, header, uri::Authority},
    middleware::Next,
    response::Response,
};
use dataviz_service_core::{ServiceError, ServiceResult};
use std::{
    collections::BTreeMap,
    fmt::Write,
    sync::{Arc, Mutex},
    time::Instant,
};
use uuid::Uuid;

pub const HTTP_REQUESTS_TOTAL: &str = "dataviz_http_requests_total";
pub const HTTP_REQUEST_LATENCY_SECONDS: &str = "dataviz_http_request_latency_seconds";
pub const UNMATCHED_ROUTE: &str = "unmatched";

#[derive(Clone)]
pub(crate) struct RouteLabel(pub &'static str);
type Samples = BTreeMap<Vec<(String, String)>, f64>;

#[derive(Default)]
pub struct MetricsRegistry {
    samples: Mutex<BTreeMap<String, Samples>>,
}

pub fn status_class(status: u16) -> String {
    format!("{}xx", status / 100)
}

impl MetricsRegistry {
    pub fn inc(&self, name: &str, labels: &[(&str, &str)], value: f64) -> ServiceResult<()> {
        if !value.is_finite() || value < 0.0 {
            return Err(ServiceError::bad_request(
                "counter values must be non-negative",
            ));
        }
        let mut key = labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<Vec<_>>();
        key.sort_unstable();
        let mut all = self
            .samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *all.entry(name.into()).or_default().entry(key).or_default() += value;
        Ok(())
    }
    fn observe(&self, method: &str, route: &str, status: u16, elapsed: f64) {
        let _ = self.inc(
            HTTP_REQUESTS_TOTAL,
            &[
                ("method", method),
                ("route", route),
                ("status_class", &status_class(status)),
            ],
            1.0,
        );
        for (suffix, value) in [("count", 1.0), ("sum", elapsed)] {
            let _ = self.inc(
                &format!("{HTTP_REQUEST_LATENCY_SECONDS}_{suffix}"),
                &[("method", method), ("route", route)],
                value,
            );
        }
    }
    pub fn render(&self) -> String {
        let samples = self
            .samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut out = String::new();
        for (name, entries) in samples {
            let _ = writeln!(out, "# TYPE {name} counter");
            for (key, n) in entries {
                out.push_str(&name);
                if !key.is_empty() {
                    out.push('{');
                    for (i, (k, v)) in key.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        let v = v
                            .replace('\\', "\\\\")
                            .replace('\n', "\\n")
                            .replace('"', "\\\"");
                        let _ = write!(out, "{k}=\"{v}\"");
                    }
                    out.push('}');
                }
                let raw = if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
                    (n as i64).to_string()
                } else {
                    dataviz_pycompat::float_repr(n)
                };
                let _ = writeln!(out, " {raw}");
            }
        }
        out
    }
}

fn trusted(req: &Request, hosts: &[String]) -> bool {
    let mut values = req.headers().get_all(header::HOST).iter();
    let host = match values.next() {
        Some(v) => v.to_str().ok().and_then(|s| s.parse::<Authority>().ok()),
        None => req.uri().authority().cloned(),
    };
    if values.next().is_some() {
        return false;
    }
    host.is_some_and(|authority| {
        let name = authority.host();
        !authority.as_str().contains('@')
            && hosts.iter().any(|pattern| {
                pattern == name
                    || pattern
                        .strip_prefix('*')
                        .is_some_and(|suffix| name.ends_with(suffix))
            })
    })
}

fn vary(headers: &mut HeaderMap, name: &'static str) {
    let mut parts = headers
        .get_all(header::VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if parts.iter().any(|p| p.eq_ignore_ascii_case(name)) {
        return;
    }
    parts.push(name);
    if let Ok(v) = HeaderValue::from_str(&parts.join(", ")) {
        headers.insert(header::VARY, v);
    }
}

const CORS_HEADERS: &str = "Accept, Accept-Language, Authorization, Content-Language, Content-Type, Idempotency-Key, If-Match, X-Upload-Link";
const CORS_METHODS: &str = "GET, POST, PATCH, DELETE";

fn preflight(headers: &HeaderMap, origin: Option<&HeaderValue>) -> Response {
    let mut failures = Vec::new();
    if origin.is_none() {
        failures.push("origin");
    }
    if !CORS_METHODS
        .split(", ")
        .any(|m| m == header_value(headers, "access-control-request-method"))
    {
        failures.push("method");
    }
    for value in headers.get_all(header::ACCESS_CONTROL_REQUEST_HEADERS) {
        if value.to_str().map_or(true, |s| {
            s.split(',').any(|h| {
                !CORS_HEADERS
                    .split(", ")
                    .any(|allowed| allowed.eq_ignore_ascii_case(h.trim()))
            })
        }) {
            failures.push("headers");
            break;
        }
    }
    let mut res = if failures.is_empty() {
        response(200, "OK", "text/plain; charset=utf-8")
    } else {
        response(
            400,
            format!("Disallowed CORS {}", failures.join(", ")),
            "text/plain; charset=utf-8",
        )
    };
    let out = res.headers_mut();
    out.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static(CORS_METHODS),
    );
    out.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(CORS_HEADERS),
    );
    out.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
    vary(out, "Origin");
    res
}

pub(crate) async fn middleware(
    State(app): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let start = Instant::now();
    let request_id = Uuid::new_v4().to_string();
    let method = req.method().clone();
    let metrics = req.uri().path() == "/metrics";
    let private = req.uri().path().starts_with("/api/");
    let trusted = trusted(&req, &app.hosts);
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .filter(|v| trusted && app.origins.iter().any(|s| v.as_bytes() == s.as_bytes()))
        .cloned();
    let mut res = if !trusted {
        response(400, "Invalid host header", "text/plain; charset=utf-8")
    } else if method == Method::OPTIONS
        && req.headers().contains_key(header::ORIGIN)
        && req
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
    {
        preflight(req.headers(), origin.as_ref())
    } else {
        if let Ok(value) = HeaderValue::from_str(&request_id) {
            req.headers_mut().insert("x-request-id", value);
        }
        next.run(req).await
    };
    let image = res
        .extensions()
        .get::<crate::query::ImmutableImage>()
        .is_some();
    let headers = res.headers_mut();
    headers.remove(header::ACCESS_CONTROL_ALLOW_CREDENTIALS);
    headers.remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
    if let Some(origin) = origin {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        vary(headers, "Origin");
    }
    if private {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(if image {
                "private, max-age=31536000, immutable"
            } else {
                "private, no-store"
            }),
        );
        vary(headers, "Authorization");
    }
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        headers.insert("x-request-id", value);
    }
    let route = res
        .extensions()
        .get::<RouteLabel>()
        .map_or(UNMATCHED_ROUTE, |s| s.0)
        .replace('}', ":str}");
    let method = match method.as_str() {
        m @ ("GET" | "POST" | "HEAD" | "PATCH" | "PUT" | "DELETE" | "OPTIONS") => m,
        _ => "OTHER",
    };
    let status = res.status().as_u16();
    let elapsed = start.elapsed().as_secs_f64();
    if !metrics {
        app.metrics.observe(method, &route, status, elapsed);
    }
    tracing::info!(%request_id,method,%route,status,elapsed_seconds=elapsed,"http_request");
    res
}
