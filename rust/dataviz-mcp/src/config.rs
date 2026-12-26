use std::fmt;
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;
use url::{Host, Url};

pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const MIN_TIMEOUT_MS: u64 = 100;
pub const MAX_TIMEOUT_MS: u64 = 60_000;
pub const DEFAULT_MAX_UPSTREAM_BYTES: usize = 2 * 1024 * 1024;
pub const MIN_UPSTREAM_BYTES: usize = 16_384;
pub const MAX_UPSTREAM_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_HTTP_BIND: &str = "127.0.0.1:8787";
pub const DEFAULT_HTTP_PATH: &str = "/mcp";
pub const DEFAULT_MAX_HTTP_BODY_BYTES: usize = 1_048_576;
pub const MIN_HTTP_BODY_BYTES: usize = 1_024;
pub const MAX_HTTP_BODY_BYTES: usize = 1_048_576;
pub const DEFAULT_MAX_CONCURRENT_REQUESTS: usize = 64;
pub const MIN_CONCURRENT_REQUESTS: usize = 1;
pub const MAX_CONCURRENT_REQUESTS: usize = 1_024;
pub const DEFAULT_HEADER_TIMEOUT_MS: u64 = 5_000;
const MAX_TOKEN_FILE_BYTES: u64 = 65_536;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolsMode {
    #[default]
    Compact,
    Adaptive,
    Code,
    Full,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ServiceConfig {
    pub tools_mode: ToolsMode,
    pub service_url: Url,
    pub oidc_token: String,
    pub timeout: Duration,
    pub max_upstream_bytes: usize,
}

impl fmt::Debug for ServiceConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceConfig")
            .field("tools_mode", &self.tools_mode)
            .field("service_url", &sanitized_url_display(&self.service_url))
            .field("oidc_token", &"[REDACTED]")
            .field("timeout", &self.timeout)
            .field("max_upstream_bytes", &self.max_upstream_bytes)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct HttpServerConfig {
    pub tools_mode: ToolsMode,
    pub service_url: Url,
    pub bind_addr: SocketAddr,
    pub path: String,
    pub allowed_hosts: Vec<String>,
    pub allowed_origins: Vec<String>,
    pub timeout: Duration,
    pub header_timeout: Duration,
    pub max_upstream_bytes: usize,
    pub max_request_body_bytes: usize,
    pub max_concurrent_requests: usize,
}

impl fmt::Debug for HttpServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpServerConfig")
            .field("tools_mode", &self.tools_mode)
            .field("service_url", &sanitized_url_display(&self.service_url))
            .field("bind_addr", &self.bind_addr)
            .field("path", &self.path)
            .field("allowed_hosts", &self.allowed_hosts)
            .field("allowed_origins", &self.allowed_origins)
            .field("timeout", &self.timeout)
            .field("header_timeout", &self.header_timeout)
            .field("max_upstream_bytes", &self.max_upstream_bytes)
            .field("max_request_body_bytes", &self.max_request_body_bytes)
            .field("max_concurrent_requests", &self.max_concurrent_requests)
            .finish()
    }
}

pub fn sanitized_url_display(url: &Url) -> String {
    let host = url.host_str().unwrap_or("<invalid>");
    match url.port() {
        Some(port) => format!("{}://{host}:{port}{}", url.scheme(), url.path()),
        None => format!("{}://{host}{}", url.scheme(), url.path()),
    }
}

impl ServiceConfig {
    pub fn from_values(
        service_url: &str,
        oidc_token: &str,
        timeout_ms: u64,
        max_upstream_bytes: usize,
    ) -> Result<Self, String> {
        let parsed = parse_service_url(service_url)?;
        let token = validate_token(oidc_token)?;
        let timeout = validate_timeout_ms(timeout_ms)?;
        let max_upstream_bytes = validate_max_upstream_bytes(max_upstream_bytes)?;
        Ok(Self {
            tools_mode: ToolsMode::default(),
            service_url: parsed,
            oidc_token: token,
            timeout,
            max_upstream_bytes,
        })
    }

    pub fn from_env() -> Result<Self, String> {
        let raw_url = std::env::var("DATAVIZ_MCP_SERVICE_URL")
            .map_err(|_| "DATAVIZ_MCP_SERVICE_URL is required".to_string())?;
        let token = load_secret("DATAVIZ_MCP_OIDC_TOKEN")?;
        let timeout_ms = parse_env_int("DATAVIZ_MCP_TIMEOUT_MS", DEFAULT_TIMEOUT_MS)?;
        let max_upstream_bytes =
            parse_env_int("DATAVIZ_MCP_MAX_UPSTREAM_BYTES", DEFAULT_MAX_UPSTREAM_BYTES)?;
        Self::from_values(&raw_url, &token, timeout_ms, max_upstream_bytes)
    }
}

impl HttpServerConfig {
    #[allow(clippy::too_many_arguments)]
    pub fn from_values(
        service_url: &str,
        bind_addr: &str,
        allow_non_loopback: bool,
        path: &str,
        allowed_hosts: Vec<String>,
        allowed_origins: Vec<String>,
        timeout_ms: u64,
        max_upstream_bytes: usize,
        max_request_body_bytes: usize,
        max_concurrent_requests: usize,
    ) -> Result<Self, String> {
        let parsed_url = parse_service_url(service_url)?;
        let addr: SocketAddr = bind_addr.trim().parse().map_err(|_| {
            "DATAVIZ_MCP_HTTP_BIND must be a valid IP:port socket address".to_string()
        })?;
        if !allow_non_loopback && !addr.ip().is_loopback() {
            return Err(
                "DATAVIZ_MCP_HTTP_BIND must use a loopback IP unless DATAVIZ_MCP_HTTP_ALLOW_NON_LOOPBACK=true".into(),
            );
        }
        let clean_path = validate_http_path(path)?;
        let clean_hosts = validate_allowed_hosts(allowed_hosts)?;
        let clean_origins = validate_allowed_origins(allowed_origins)?;
        let timeout = validate_timeout_ms(timeout_ms)?;
        let header_timeout = Duration::from_millis(DEFAULT_HEADER_TIMEOUT_MS).min(timeout);
        let max_upstream_bytes = validate_max_upstream_bytes(max_upstream_bytes)?;
        if !(MIN_HTTP_BODY_BYTES..=MAX_HTTP_BODY_BYTES).contains(&max_request_body_bytes) {
            return Err(format!(
                "DATAVIZ_MCP_MAX_HTTP_BODY_BYTES must be within [{MIN_HTTP_BODY_BYTES}, {MAX_HTTP_BODY_BYTES}]"
            ));
        }
        if !(MIN_CONCURRENT_REQUESTS..=MAX_CONCURRENT_REQUESTS).contains(&max_concurrent_requests) {
            return Err(format!(
                "DATAVIZ_MCP_MAX_CONCURRENT_REQUESTS must be within [{MIN_CONCURRENT_REQUESTS}, {MAX_CONCURRENT_REQUESTS}]"
            ));
        }
        Ok(Self {
            tools_mode: ToolsMode::default(),
            service_url: parsed_url,
            bind_addr: addr,
            path: clean_path,
            allowed_hosts: clean_hosts,
            allowed_origins: clean_origins,
            timeout,
            header_timeout,
            max_upstream_bytes,
            max_request_body_bytes,
            max_concurrent_requests,
        })
    }

    pub fn from_env() -> Result<Self, String> {
        if std::env::var("DATAVIZ_MCP_OIDC_TOKEN")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
            || std::env::var("DATAVIZ_MCP_OIDC_TOKEN_FILE")
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
        {
            return Err(
                "Static OIDC token environment variables are forbidden in --http mode".into(),
            );
        }
        let raw_url = std::env::var("DATAVIZ_MCP_SERVICE_URL")
            .map_err(|_| "DATAVIZ_MCP_SERVICE_URL is required".to_string())?;
        let raw_bind = std::env::var("DATAVIZ_MCP_HTTP_BIND")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_HTTP_BIND.to_string());
        let allow_non_loopback = parse_env_bool("DATAVIZ_MCP_HTTP_ALLOW_NON_LOOPBACK")?;
        let raw_path = std::env::var("DATAVIZ_MCP_HTTP_PATH")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_HTTP_PATH.to_string());
        let raw_hosts = std::env::var("DATAVIZ_MCP_ALLOWED_HOSTS")
            .map_err(|_| "DATAVIZ_MCP_ALLOWED_HOSTS is required in --http mode".to_string())?;
        let allowed_hosts = split_csv_list(&raw_hosts, "DATAVIZ_MCP_ALLOWED_HOSTS", false)?;
        let allowed_origins = match std::env::var("DATAVIZ_MCP_ALLOWED_ORIGINS") {
            Ok(raw) if !raw.trim().is_empty() => {
                split_csv_list(&raw, "DATAVIZ_MCP_ALLOWED_ORIGINS", true)?
            }
            _ => Vec::new(),
        };
        let timeout_ms = parse_env_int("DATAVIZ_MCP_TIMEOUT_MS", DEFAULT_TIMEOUT_MS)?;
        let max_upstream_bytes =
            parse_env_int("DATAVIZ_MCP_MAX_UPSTREAM_BYTES", DEFAULT_MAX_UPSTREAM_BYTES)?;
        let max_request_body_bytes = parse_env_int(
            "DATAVIZ_MCP_MAX_HTTP_BODY_BYTES",
            DEFAULT_MAX_HTTP_BODY_BYTES,
        )?;
        let max_concurrent_requests = parse_env_int(
            "DATAVIZ_MCP_MAX_CONCURRENT_REQUESTS",
            DEFAULT_MAX_CONCURRENT_REQUESTS,
        )?;
        Self::from_values(
            &raw_url,
            &raw_bind,
            allow_non_loopback,
            &raw_path,
            allowed_hosts,
            allowed_origins,
            timeout_ms,
            max_upstream_bytes,
            max_request_body_bytes,
            max_concurrent_requests,
        )
    }
}

fn parse_env_int<T: std::str::FromStr>(name: &str, default: T) -> Result<T, String> {
    match std::env::var(name) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<T>()
            .map_err(|_| format!("{name} must be an integer")),
        _ => Ok(default),
    }
}

fn parse_env_bool(name: &str) -> Result<bool, String> {
    match std::env::var(name) {
        Ok(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "false" => Ok(false),
            "1" | "true" => Ok(true),
            _ => Err(format!("{name} must be true or false")),
        },
        Err(_) => Ok(false),
    }
}

fn split_csv_list(raw: &str, name: &str, allow_empty_raw: bool) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        if allow_empty_raw {
            return Ok(Vec::new());
        }
        return Err(format!("{name} must not be empty"));
    }
    let mut items = Vec::new();
    for part in trimmed.split(',') {
        let item = part.trim();
        if item.is_empty() {
            return Err(format!("{name} must not contain empty entries"));
        }
        items.push(item.to_string());
    }
    Ok(items)
}

fn validate_timeout_ms(timeout_ms: u64) -> Result<Duration, String> {
    if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(format!(
            "DATAVIZ_MCP_TIMEOUT_MS must be within [{MIN_TIMEOUT_MS}, {MAX_TIMEOUT_MS}]"
        ));
    }
    Ok(Duration::from_millis(timeout_ms))
}

fn validate_max_upstream_bytes(max_upstream_bytes: usize) -> Result<usize, String> {
    if !(MIN_UPSTREAM_BYTES..=MAX_UPSTREAM_BYTES).contains(&max_upstream_bytes) {
        return Err(format!(
            "DATAVIZ_MCP_MAX_UPSTREAM_BYTES must be within [{MIN_UPSTREAM_BYTES}, {MAX_UPSTREAM_BYTES}]"
        ));
    }
    Ok(max_upstream_bytes)
}

fn validate_http_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || !trimmed.starts_with('/') {
        return Err("DATAVIZ_MCP_HTTP_PATH must be a bounded path starting with '/'".into());
    }
    if trimmed.contains("..")
        || trimmed
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || matches!(b, b'?' | b'#' | b'\\' | b'%'))
    {
        return Err("DATAVIZ_MCP_HTTP_PATH contains disallowed characters".into());
    }
    if trimmed.len() > 1 && trimmed.ends_with('/') {
        return Err("DATAVIZ_MCP_HTTP_PATH must not have a trailing slash".into());
    }
    Ok(trimmed.to_string())
}

fn validate_allowed_hosts(hosts: Vec<String>) -> Result<Vec<String>, String> {
    if hosts.is_empty() {
        return Err("DATAVIZ_MCP_ALLOWED_HOSTS must include at least one explicit host".into());
    }
    let mut cleaned = Vec::with_capacity(hosts.len());
    for raw in hosts {
        let host = raw.trim();
        if host.is_empty()
            || host.contains('*')
            || host.contains('@')
            || host.bytes().any(|b| b <= 0x20 || b == 0x7f)
        {
            return Err(
                "DATAVIZ_MCP_ALLOWED_HOSTS entries must be explicit non-wildcard hosts".into(),
            );
        }
        let authority: http::uri::Authority = host.parse().map_err(|_| {
            "DATAVIZ_MCP_ALLOWED_HOSTS contains an invalid host authority".to_string()
        })?;
        if authority.as_str() != host || authority.host().is_empty() {
            return Err("DATAVIZ_MCP_ALLOWED_HOSTS contains an invalid host authority".into());
        }
        cleaned.push(host.to_string());
    }
    Ok(cleaned)
}

fn validate_allowed_origins(origins: Vec<String>) -> Result<Vec<String>, String> {
    let mut cleaned = Vec::with_capacity(origins.len());
    for raw in origins {
        let origin = raw.trim();
        if origin.is_empty()
            || origin.contains('*')
            || origin.bytes().any(|b| b <= 0x20 || b == 0x7f)
        {
            return Err(
                "DATAVIZ_MCP_ALLOWED_ORIGINS entries must be explicit non-wildcard origins".into(),
            );
        }
        if origin.eq_ignore_ascii_case("null") {
            cleaned.push("null".to_string());
            continue;
        }
        let parsed = Url::parse(origin).map_err(|_| {
            "DATAVIZ_MCP_ALLOWED_ORIGINS contains an invalid origin URL".to_string()
        })?;
        if !matches!(parsed.scheme(), "http" | "https")
            || parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !matches!(parsed.path(), "" | "/")
            || origin.ends_with('/')
        {
            return Err("DATAVIZ_MCP_ALLOWED_ORIGINS entries must be scheme://host[:port]".into());
        }
        cleaned.push(origin.to_string());
    }
    Ok(cleaned)
}

fn load_secret(name: &str) -> Result<String, String> {
    let direct = std::env::var(name).ok().filter(|v| !v.is_empty());
    let file_env = format!("{name}_FILE");
    let file_path = std::env::var(&file_env).ok().filter(|v| !v.is_empty());
    match (direct, file_path) {
        (Some(val), None) => Ok(val),
        (None, Some(path_str)) => {
            let path = Path::new(path_str.trim());
            let meta =
                fs::metadata(path).map_err(|_| format!("{file_env} could not be accessed"))?;
            if !meta.is_file() || meta.len() > MAX_TOKEN_FILE_BYTES {
                return Err(format!("{file_env} must point to a bounded regular file"));
            }
            fs::read_to_string(path).map_err(|_| format!("{file_env} could not be read as UTF-8"))
        }
        (Some(_), Some(_)) => Err(format!("Set exactly one of {name} or {file_env}")),
        (None, None) => Err(format!("Set one of {name} or {file_env}")),
    }
}

fn validate_token(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TOKEN_FILE_BYTES as usize {
        return Err("DATAVIZ_MCP_OIDC_TOKEN must be non-empty and bounded".into());
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err("DATAVIZ_MCP_OIDC_TOKEN must not contain whitespace or control bytes".into());
    }
    Ok(trimmed.to_string())
}

pub fn parse_service_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("DATAVIZ_MCP_SERVICE_URL must not be empty".into());
    }
    let mut parsed = Url::parse(trimmed)
        .map_err(|_| "DATAVIZ_MCP_SERVICE_URL must be a valid HTTP(S) URL".to_string())?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("DATAVIZ_MCP_SERVICE_URL must not contain credentials".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("DATAVIZ_MCP_SERVICE_URL must not include query or fragment".into());
    }
    match parsed.scheme() {
        "https" => {
            if parsed.host_str().is_none() {
                return Err("DATAVIZ_MCP_SERVICE_URL must specify a host".into());
            }
        }
        "http" => {
            if !is_loopback_host(&parsed) {
                return Err(
                    "Plain http DATAVIZ_MCP_SERVICE_URL is permitted only for loopback hosts"
                        .into(),
                );
            }
        }
        _ => return Err("DATAVIZ_MCP_SERVICE_URL scheme must be https or loopback http".into()),
    }
    let cleaned_path = parsed.path().trim_end_matches('/').to_string();
    parsed.set_path(&cleaned_path);
    Ok(parsed)
}

fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(addr)) => addr.is_loopback(),
        Some(Host::Ipv6(addr)) => addr.is_loopback(),
        None => false,
    }
}
