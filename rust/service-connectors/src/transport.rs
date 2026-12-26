use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, redirect};
use serde_json::{Map, Value, json};
use url::{Host, Url};

pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, PartialEq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Map<String, Value>>,
}

impl HttpRequest {
    pub fn new(
        method: impl Into<String>,
        url: impl Into<String>,
        headers: BTreeMap<String, String>,
        body: Option<Map<String, Value>>,
    ) -> Self {
        Self {
            method: method.into(),
            url: url.into(),
            headers,
            body,
        }
    }
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq)]
pub struct HttpResponse {
    pub status: u16,
    pub payload: Option<Value>,
    pub headers: BTreeMap<String, String>,
}

impl HttpResponse {
    pub fn new(status: u16, payload: Option<Value>, headers: BTreeMap<String, String>) -> Self {
        Self {
            status,
            payload,
            headers,
        }
    }
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    InvalidOrigin(String),
    SsrfBlocked(String),
    ResponseTooLarge,
    InvalidJson,
    Timeout(String),
    Unavailable(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOrigin(msg) | Self::SsrfBlocked(msg) | Self::Timeout(msg) => {
                f.write_str(msg)
            }
            Self::ResponseTooLarge => f.write_str("source response exceeds byte budget"),
            Self::InvalidJson => f.write_str("source response is not valid JSON"),
            Self::Unavailable(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for TransportError {}

#[async_trait]
pub trait HttpTransport: Send + Sync {
    async fn send(
        &self,
        request: HttpRequest,
        timeout_seconds: f64,
    ) -> Result<HttpResponse, TransportError>;
}

#[async_trait]
pub trait DnsResolver: Send + Sync {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, std::io::Error>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDnsResolver;

#[async_trait]
impl DnsResolver for SystemDnsResolver {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, std::io::Error> {
        let resolved = tokio::net::lookup_host((host, port)).await?;
        Ok(resolved.collect())
    }
}

fn in_v4_cidr(addr: Ipv4Addr, base: [u8; 4], prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        !0u32 << (32 - prefix)
    };
    (u32::from(addr) & mask) == (u32::from(Ipv4Addr::from(base)) & mask)
}

fn in_v6_cidr(addr: Ipv6Addr, base: [u16; 8], prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        !0u128 << (128 - prefix)
    };
    (u128::from(addr) & mask) == (u128::from(Ipv6Addr::from(base)) & mask)
}

fn is_v4_globally_routable(addr: Ipv4Addr) -> bool {
    if in_v4_cidr(addr, [100, 64, 0, 0], 10) {
        return false;
    }
    if in_v4_cidr(addr, [240, 0, 0, 0], 4) {
        return false;
    }
    let exception = in_v4_cidr(addr, [192, 0, 0, 9], 32) || in_v4_cidr(addr, [192, 0, 0, 10], 32);
    if exception {
        return true;
    }
    let private = in_v4_cidr(addr, [0, 0, 0, 0], 8)
        || in_v4_cidr(addr, [10, 0, 0, 0], 8)
        || in_v4_cidr(addr, [127, 0, 0, 0], 8)
        || in_v4_cidr(addr, [169, 254, 0, 0], 16)
        || in_v4_cidr(addr, [172, 16, 0, 0], 12)
        || in_v4_cidr(addr, [192, 0, 0, 0], 24)
        || in_v4_cidr(addr, [192, 0, 0, 170], 31)
        || in_v4_cidr(addr, [192, 0, 2, 0], 24)
        || in_v4_cidr(addr, [192, 168, 0, 0], 16)
        || in_v4_cidr(addr, [198, 18, 0, 0], 15)
        || in_v4_cidr(addr, [198, 51, 100, 0], 24)
        || in_v4_cidr(addr, [203, 0, 113, 0], 24)
        || in_v4_cidr(addr, [255, 255, 255, 255], 32);
    !private
}

fn is_v6_globally_routable(addr: Ipv6Addr) -> bool {
    if let Some(mapped) = addr.to_ipv4_mapped() {
        return is_v4_globally_routable(mapped);
    }
    let reserved = in_v6_cidr(addr, [0, 0, 0, 0, 0, 0, 0, 0], 8)
        || in_v6_cidr(addr, [0x0100, 0, 0, 0, 0, 0, 0, 0], 8)
        || in_v6_cidr(addr, [0x0200, 0, 0, 0, 0, 0, 0, 0], 7)
        || in_v6_cidr(addr, [0x0400, 0, 0, 0, 0, 0, 0, 0], 6)
        || in_v6_cidr(addr, [0x0800, 0, 0, 0, 0, 0, 0, 0], 5)
        || in_v6_cidr(addr, [0x1000, 0, 0, 0, 0, 0, 0, 0], 4)
        || in_v6_cidr(addr, [0x4000, 0, 0, 0, 0, 0, 0, 0], 3)
        || in_v6_cidr(addr, [0x6000, 0, 0, 0, 0, 0, 0, 0], 3)
        || in_v6_cidr(addr, [0x8000, 0, 0, 0, 0, 0, 0, 0], 3)
        || in_v6_cidr(addr, [0xa000, 0, 0, 0, 0, 0, 0, 0], 3)
        || in_v6_cidr(addr, [0xc000, 0, 0, 0, 0, 0, 0, 0], 3)
        || in_v6_cidr(addr, [0xe000, 0, 0, 0, 0, 0, 0, 0], 4)
        || in_v6_cidr(addr, [0xf000, 0, 0, 0, 0, 0, 0, 0], 5)
        || in_v6_cidr(addr, [0xf800, 0, 0, 0, 0, 0, 0, 0], 6)
        || in_v6_cidr(addr, [0xfe00, 0, 0, 0, 0, 0, 0, 0], 9);
    if reserved {
        return false;
    }
    let exception = in_v6_cidr(addr, [0x2001, 1, 0, 0, 0, 0, 0, 1], 128)
        || in_v6_cidr(addr, [0x2001, 1, 0, 0, 0, 0, 0, 2], 128)
        || in_v6_cidr(addr, [0x2001, 3, 0, 0, 0, 0, 0, 0], 32)
        || in_v6_cidr(addr, [0x2001, 4, 0x112, 0, 0, 0, 0, 0], 48)
        || in_v6_cidr(addr, [0x2001, 0x20, 0, 0, 0, 0, 0, 0], 28)
        || in_v6_cidr(addr, [0x2001, 0x30, 0, 0, 0, 0, 0, 0], 28);
    if exception {
        return true;
    }
    let private = in_v6_cidr(addr, [0x2001, 0, 0, 0, 0, 0, 0, 0], 23)
        || in_v6_cidr(addr, [0x2001, 0x0db8, 0, 0, 0, 0, 0, 0], 32)
        || in_v6_cidr(addr, [0x2002, 0, 0, 0, 0, 0, 0, 0], 16)
        || in_v6_cidr(addr, [0x3fff, 0, 0, 0, 0, 0, 0, 0], 20)
        || in_v6_cidr(addr, [0xfc00, 0, 0, 0, 0, 0, 0, 0], 7)
        || in_v6_cidr(addr, [0xfe80, 0, 0, 0, 0, 0, 0, 0], 10);
    !private
}

pub fn is_globally_routable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_v4_globally_routable(v4),
        IpAddr::V6(v6) => is_v6_globally_routable(v6),
    }
}

fn call_ssrf_validate(
    raw_url: &str,
    scheme: &str,
    hostname: &str,
    resolved_ips: Option<&[String]>,
) -> Result<(), TransportError> {
    let payload = json!({
        "protocol": dataviz_service_ssrf::PROTOCOL,
        "op": "validate_url",
        "url": raw_url,
        "parsed_scheme": scheme,
        "parsed_hostname": hostname,
        "resolved_ips": resolved_ips,
        "allowed_schemes": ["https"],
        "allowed_domains": Value::Null,
    });
    let encoded = serde_json::to_vec(&payload).map_err(|_| {
        TransportError::SsrfBlocked(
            "private destinations require a separate approved transport".to_owned(),
        )
    })?;
    let response_bytes = dataviz_service_ssrf::run(&encoded);
    let response: Value = serde_json::from_slice(&response_bytes).map_err(|_| {
        TransportError::SsrfBlocked(
            "private destinations require a separate approved transport".to_owned(),
        )
    })?;
    if response.get("status").and_then(Value::as_str) != Some("ok")
        || response.get("allowed").and_then(Value::as_bool) != Some(true)
    {
        return Err(TransportError::SsrfBlocked(
            "private destinations require a separate approved transport".to_owned(),
        ));
    }
    Ok(())
}

pub fn check_ip_ssrf(ip: IpAddr) -> Result<(), TransportError> {
    let ip_text = ip.to_string();
    let url = match ip {
        IpAddr::V4(_) => format!("https://{ip_text}/"),
        IpAddr::V6(_) => format!("https://[{ip_text}]/"),
    };
    call_ssrf_validate(&url, "https", &ip_text, None)?;
    if !is_globally_routable(ip) {
        return Err(TransportError::SsrfBlocked(
            "private destinations require a separate approved transport".to_owned(),
        ));
    }
    Ok(())
}

pub fn validate_https_origin(raw_url: &str) -> Result<(Url, String), TransportError> {
    let invalid = || TransportError::InvalidOrigin("source requires an HTTPS origin".to_owned());
    let Some(after_scheme) = raw_url.strip_prefix("https://") else {
        return Err(invalid());
    };
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return Err(invalid());
    }
    let parsed = Url::parse(raw_url).map_err(|_| invalid())?;
    let host = match parsed.host() {
        Some(Host::Domain(domain)) if !domain.is_empty() => domain.to_owned(),
        Some(Host::Ipv4(v4)) => v4.to_string(),
        Some(Host::Ipv6(v6)) => v6.to_string(),
        _ => {
            return Err(TransportError::InvalidOrigin(
                "source requires an HTTPS origin".to_owned(),
            ));
        }
    };
    if parsed.scheme() != "https"
        || !matches!(parsed.port(), None | Some(443))
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(TransportError::InvalidOrigin(
            "source requires an HTTPS origin".to_owned(),
        ));
    }
    Ok((parsed, host))
}

pub async fn validate_and_resolve_pinned(
    raw_url: &str,
    resolver: &dyn DnsResolver,
    timeout_seconds: f64,
) -> Result<(Url, String, Vec<SocketAddr>, Duration), TransportError> {
    let (parsed, host) = validate_https_origin(raw_url)?;
    if !timeout_seconds.is_finite() || timeout_seconds <= 0.0 {
        return Err(TransportError::Timeout(
            "source connection deadline exceeded".to_owned(),
        ));
    }
    let total = Duration::from_secs_f64(timeout_seconds);
    let started = Instant::now();

    call_ssrf_validate(raw_url, "https", &host, None)?;

    let addrs = match parsed.host() {
        Some(Host::Ipv4(v4)) => {
            let ip = IpAddr::V4(v4);
            check_ip_ssrf(ip)?;
            vec![SocketAddr::new(ip, 443)]
        }
        Some(Host::Ipv6(v6)) => {
            let ip = IpAddr::V6(v6);
            check_ip_ssrf(ip)?;
            vec![SocketAddr::new(ip, 443)]
        }
        Some(Host::Domain(_)) => {
            let remaining = total
                .checked_sub(started.elapsed())
                .filter(|d| !d.is_zero())
                .ok_or_else(|| {
                    TransportError::Timeout("source connection deadline exceeded".to_owned())
                })?;
            let resolved = tokio::time::timeout(remaining, resolver.resolve(&host, 443))
                .await
                .map_err(|_| {
                    TransportError::Timeout("source connection deadline exceeded".to_owned())
                })?
                .map_err(|_| TransportError::Unavailable("source DNS lookup failed".to_owned()))?;
            if resolved.is_empty() {
                return Err(TransportError::Unavailable(
                    "no source address available".to_owned(),
                ));
            }
            let ip_strings: Vec<String> =
                resolved.iter().map(|addr| addr.ip().to_string()).collect();
            call_ssrf_validate(raw_url, "https", &host, Some(&ip_strings))?;
            for addr in &resolved {
                check_ip_ssrf(addr.ip())?;
            }
            resolved
                .into_iter()
                .map(|addr| SocketAddr::new(addr.ip(), 443))
                .collect()
        }
        None => {
            return Err(TransportError::InvalidOrigin(
                "source requires an HTTPS origin".to_owned(),
            ));
        }
    };

    let remaining = total
        .checked_sub(started.elapsed())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| TransportError::Timeout("source connection deadline exceeded".to_owned()))?;
    Ok((parsed, host, addrs, remaining))
}

pub fn build_pinned_client(
    host: &str,
    addrs: &[SocketAddr],
    timeout: Duration,
) -> Result<Client, TransportError> {
    if host.is_empty() || addrs.is_empty() {
        return Err(TransportError::Unavailable(
            "no source address available".to_owned(),
        ));
    }
    if timeout.is_zero() {
        return Err(TransportError::Timeout(
            "source connection deadline exceeded".to_owned(),
        ));
    }
    for addr in addrs {
        check_ip_ssrf(addr.ip())?;
    }
    Client::builder()
        .use_rustls_tls()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .resolve_to_addrs(host, addrs)
        .timeout(timeout)
        .connect_timeout(timeout)
        .build()
        .map_err(|_| TransportError::Unavailable("failed to build HTTP client".to_owned()))
}

pub struct ReqwestTransport {
    resolver: Arc<dyn DnsResolver>,
}

impl ReqwestTransport {
    pub fn new() -> Self {
        Self {
            resolver: Arc::new(SystemDnsResolver),
        }
    }

    pub fn with_resolver(resolver: Arc<dyn DnsResolver>) -> Self {
        Self { resolver }
    }
}

impl Default for ReqwestTransport {
    fn default() -> Self {
        Self::new()
    }
}

fn filter_request_headers(headers: &BTreeMap<String, String>) -> Result<HeaderMap, TransportError> {
    let keys: Vec<String> = headers.keys().cloned().collect();
    let host_positions: BTreeSet<usize> = crate::sdk::header_positions(&keys, "host")
        .map_err(|_| TransportError::InvalidOrigin("invalid request headers".to_owned()))?
        .into_iter()
        .collect();
    let mut out = HeaderMap::new();
    for (idx, (key, value)) in headers.iter().enumerate() {
        if host_positions.contains(&idx) {
            continue;
        }
        let name = HeaderName::from_bytes(key.as_bytes())
            .map_err(|_| TransportError::InvalidOrigin("invalid request header name".to_owned()))?;
        let val = HeaderValue::from_str(value).map_err(|_| {
            TransportError::InvalidOrigin("invalid request header value".to_owned())
        })?;
        out.insert(name, val);
    }
    Ok(out)
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn send(
        &self,
        request: HttpRequest,
        timeout_seconds: f64,
    ) -> Result<HttpResponse, TransportError> {
        let (parsed, host, addrs, remaining) =
            validate_and_resolve_pinned(&request.url, self.resolver.as_ref(), timeout_seconds)
                .await?;
        let headers = filter_request_headers(&request.headers)?;
        let method = Method::from_bytes(request.method.as_bytes())
            .map_err(|_| TransportError::InvalidOrigin("invalid HTTP method".to_owned()))?;
        let client = build_pinned_client(&host, &addrs, remaining)?;

        let mut builder = client.request(method, parsed).headers(headers);
        if let Some(body) = request.body {
            let encoded = serde_json::to_vec(&Value::Object(body))
                .map_err(|_| TransportError::InvalidJson)?;
            builder = builder.body(encoded);
        }

        let mut response = builder.send().await.map_err(|err| {
            if err.is_timeout() {
                TransportError::Timeout("source request timed out".to_owned())
            } else {
                TransportError::Unavailable("source HTTP request failed".to_owned())
            }
        })?;

        let status = response.status().as_u16();
        let mut response_headers = BTreeMap::new();
        for (name, value) in response.headers() {
            let text = String::from_utf8_lossy(value.as_bytes()).into_owned();
            response_headers.insert(name.as_str().to_owned(), text);
        }

        if !(200..300).contains(&status) {
            return Ok(HttpResponse::new(status, None, response_headers));
        }

        let mut buffer = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|err| {
            if err.is_timeout() {
                TransportError::Timeout("source response timed out".to_owned())
            } else {
                TransportError::Unavailable("source HTTP response failed".to_owned())
            }
        })? {
            if buffer.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(TransportError::ResponseTooLarge);
            }
            buffer.extend_from_slice(&chunk);
        }

        let payload: Value =
            serde_json::from_slice(&buffer).map_err(|_| TransportError::InvalidJson)?;
        Ok(HttpResponse::new(status, Some(payload), response_headers))
    }
}
