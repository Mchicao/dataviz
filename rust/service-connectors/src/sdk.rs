use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fmt::Write as _;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDateTime, Utc};
use dataviz_pycompat::parse_float;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use url::{Host, Url};

use crate::contracts::{
    CredentialRef, EnterpriseBinding, EnterpriseEvidence, EnterpriseReadContext,
    EnterpriseReadResult, ErrorCategory, EvidenceKind, StoppedReason,
};
use crate::json_fmt::python_json_dumps;
use crate::transport::{HttpRequest, HttpTransport, ReqwestTransport, TransportError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectorInputError {
    Value(String),
    Key(String),
    Type(String),
    Overflow(String),
    Unsupported(String),
    Bridge(String),
}

impl fmt::Display for ConnectorInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Value(msg)
            | Self::Key(msg)
            | Self::Type(msg)
            | Self::Overflow(msg)
            | Self::Unsupported(msg)
            | Self::Bridge(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ConnectorInputError {}

#[derive(Clone, PartialEq, Eq)]
pub struct EnterpriseConnectorError {
    pub category: ErrorCategory,
    pub connector_id: String,
    pub status: Option<u16>,
}

impl EnterpriseConnectorError {
    pub fn new(
        category: ErrorCategory,
        connector_id: impl Into<String>,
        status: Option<u16>,
    ) -> Self {
        Self {
            category,
            connector_id: connector_id.into(),
            status,
        }
    }
}

impl fmt::Display for EnterpriseConnectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(status) if status != 0 => {
                write!(
                    f,
                    "{}: {} (HTTP {status})",
                    self.connector_id, self.category
                )
            }
            _ => write!(f, "{}: {}", self.connector_id, self.category),
        }
    }
}

impl fmt::Debug for EnterpriseConnectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnterpriseConnectorError")
            .field("category", &self.category)
            .field("connector_id", &self.connector_id)
            .field("status", &self.status)
            .finish()
    }
}

impl std::error::Error for EnterpriseConnectorError {}

pub type SecretResolver =
    Arc<dyn Fn(&CredentialRef) -> Result<BTreeMap<String, String>, String> + Send + Sync>;

pub trait Clock: Send + Sync {
    fn monotonic(&self) -> f64;
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Debug)]
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn monotonic(&self) -> f64 {
        self.origin.elapsed().as_secs_f64()
    }

    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

#[async_trait]
pub trait Sleeper: Send + Sync {
    async fn sleep(&self, seconds: f64);
}

#[derive(Debug, Default, Clone, Copy)]
pub struct TokioSleeper;

#[async_trait]
impl Sleeper for TokioSleeper {
    async fn sleep(&self, seconds: f64) {
        if seconds.is_finite() && seconds > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
        }
    }
}

pub fn as_object(value: &Value) -> Result<&Map<String, Value>, ConnectorInputError> {
    value
        .as_object()
        .ok_or_else(|| ConnectorInputError::Value("source payload must be an object".to_owned()))
}

pub fn object_list(value: &Value) -> Result<Vec<&Map<String, Value>>, ConnectorInputError> {
    let items = value.as_array().ok_or_else(|| {
        ConnectorInputError::Value("source collection must be an array".to_owned())
    })?;
    items.iter().map(as_object).collect()
}

pub fn required_field<'a>(
    object: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a Value, ConnectorInputError> {
    object
        .get(key)
        .ok_or_else(|| ConnectorInputError::Key(key.to_owned()))
}

pub fn text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

pub fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn quote_plus(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-') {
            out.push(byte as char);
        } else if byte == b' ' {
            out.push('+');
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub fn form_urlencode(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{}={}", quote_plus(k), quote_plus(v)))
        .collect::<Vec<_>>()
        .join("&")
}

pub fn get_request(
    base_url: &str,
    path: &str,
    params: &[(String, String)],
    headers: &BTreeMap<String, String>,
) -> HttpRequest {
    let url = if params.is_empty() {
        format!("{base_url}{path}")
    } else {
        format!("{base_url}{path}?{}", form_urlencode(params))
    };
    HttpRequest::new("GET", url, headers.clone(), None)
}

pub fn header_positions(keys: &[String], name: &str) -> Result<Vec<usize>, ConnectorInputError> {
    Ok(keys
        .iter()
        .enumerate()
        .filter_map(|(index, key)| (key.to_lowercase() == name).then_some(index))
        .collect())
}

fn parse_http_date(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%A, %d-%b-%y %H:%M:%S GMT") {
        return Some(naive.and_utc());
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%a %b %e %H:%M:%S %Y") {
        return Some(naive.and_utc());
    }
    None
}

fn parse_retry_after_seconds(raw: &str, now: DateTime<Utc>) -> Option<f64> {
    if let Some(value) = parse_float(raw) {
        return Some(value);
    }
    let dt = parse_http_date(raw)?;
    let delta = dt - now;
    if let Some(micros) = delta.num_microseconds() {
        Some(micros as f64 / 1_000_000.0)
    } else {
        Some(delta.num_seconds() as f64)
    }
}

pub fn retry_delay(
    headers: &BTreeMap<String, String>,
    attempt: i64,
    now: DateTime<Utc>,
) -> Result<f64, ConnectorInputError> {
    let keys: Vec<String> = headers.keys().cloned().collect();
    let matches = header_positions(&keys, "retry-after")?;
    let retry_after = matches
        .first()
        .and_then(|&idx| keys.get(idx))
        .and_then(|key| headers.get(key))
        .map_or("1", String::as_str);

    if let Some(seconds) = parse_retry_after_seconds(retry_after, now) {
        return Ok(if seconds > 0.0 { seconds } else { 0.0 });
    }
    if attempt > 1023 {
        return Err(ConnectorInputError::Overflow(
            "int too large to convert to float".to_owned(),
        ));
    }
    if attempt < -1074 {
        return Ok(0.0);
    }
    Ok(2.0_f64.powi(attempt as i32))
}

pub fn http_outcome(
    status: i64,
    attempt: i64,
    max_retries: i64,
) -> Result<String, ConnectorInputError> {
    let outcome = match status {
        429 | 502 | 503 | 504 if attempt < max_retries => "retry",
        401 => "authentication",
        403 => "authorization",
        404 => "not_found",
        429 => "rate_limited",
        _ => "source_error",
    };
    Ok(outcome.to_owned())
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn cursor_repeated(cursor: &str, seen: &HashSet<String>) -> Result<bool, ConnectorInputError> {
    Ok(seen.contains(cursor))
}

pub fn cursor_repeated_bytes(cursor: &[u8], seen: &[&[u8]]) -> Result<bool, ConnectorInputError> {
    Ok(seen.contains(&cursor))
}

pub struct EvidenceInput<'a> {
    pub record_id: &'a str,
    pub kind: EvidenceKind,
    pub title: &'a str,
    pub content: &'a str,
    pub url: &'a str,
    pub updated: Option<&'a str>,
}

pub fn build_evidence(
    connector_id: &str,
    binding: &EnterpriseBinding,
    input: EvidenceInput<'_>,
    observed: DateTime<Utc>,
) -> Result<EnterpriseEvidence, ConnectorInputError> {
    if input.record_id.is_empty() {
        return Err(ConnectorInputError::Value(
            "source record identity is required".to_owned(),
        ));
    }
    let expires_at = observed
        .checked_add_signed(chrono::TimeDelta::seconds(binding.ttl_seconds))
        .ok_or_else(|| ConnectorInputError::Value("expiration timestamp overflow".to_owned()))?;
    let hash_input = json!([input.record_id, input.title, input.content, input.updated]);
    let encoded = python_json_dumps(&hash_input, false, false)
        .map_err(|err| ConnectorInputError::Value(err.message))?;
    Ok(EnterpriseEvidence {
        tenant_id: binding.tenant_id.clone(),
        source_id: binding.source_id.clone(),
        connector_id: connector_id.to_owned(),
        record_id: input.record_id.to_owned(),
        kind: input.kind,
        title: input.title.to_owned(),
        text: input.content.to_owned(),
        source_url: input.url.to_owned(),
        observed_at: observed,
        source_updated_at: input.updated.map(str::to_owned),
        expires_at,
        allowed_principals: binding.allowed_principals.clone(),
        scope: binding.scope.clone(),
        content_hash: sha256_hex(encoded.as_bytes()),
    })
}

pub fn bearer_auth_headers(
    secrets: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, ConnectorInputError> {
    let token = secrets
        .get("token")
        .ok_or_else(|| ConnectorInputError::Key("token".to_owned()))?;
    if token.is_empty() || token.contains(['\r', '\n']) {
        return Err(ConnectorInputError::Value("invalid credential".to_owned()));
    }
    let mut headers = BTreeMap::new();
    headers.insert("Authorization".to_owned(), format!("Bearer {token}"));
    Ok(headers)
}

pub type RecordPage = (Vec<Map<String, Value>>, Option<String>);

pub trait EnterpriseAdapter: Send + Sync {
    fn connector_id(&self) -> &'static str;

    fn auth_headers(
        &self,
        secrets: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, ConnectorInputError> {
        bearer_auth_headers(secrets)
    }

    fn page_request(
        &self,
        base_url: &str,
        binding: &EnterpriseBinding,
        cursor: Option<&str>,
        size: usize,
        headers: &BTreeMap<String, String>,
        now: DateTime<Utc>,
    ) -> Result<HttpRequest, ConnectorInputError>;

    fn parse_page(&self, payload: Option<&Value>) -> Result<RecordPage, ConnectorInputError>;

    fn normalize(
        &self,
        base_url: &str,
        binding: &EnterpriseBinding,
        item: &Map<String, Value>,
        observed: DateTime<Utc>,
    ) -> Result<EnterpriseEvidence, ConnectorInputError>;
}

#[derive(Clone)]
pub struct ConnectorRuntime {
    pub transport: Arc<dyn HttpTransport>,
    pub clock: Arc<dyn Clock>,
    pub sleeper: Arc<dyn Sleeper>,
}

impl Default for ConnectorRuntime {
    fn default() -> Self {
        Self {
            transport: Arc::new(ReqwestTransport::new()),
            clock: Arc::new(SystemClock::new()),
            sleeper: Arc::new(TokioSleeper),
        }
    }
}

pub struct EnterpriseConnector {
    binding: EnterpriseBinding,
    base_url: String,
    adapter: Arc<dyn EnterpriseAdapter>,
    secret_resolver: SecretResolver,
    transport: Arc<dyn HttpTransport>,
    clock: Arc<dyn Clock>,
    sleeper: Arc<dyn Sleeper>,
    pub binding_generation: Option<i64>,
}

impl EnterpriseConnector {
    pub fn new(
        binding: EnterpriseBinding,
        base_url: &str,
        allowed_hosts: &[String],
        adapter: Arc<dyn EnterpriseAdapter>,
        secret_resolver: SecretResolver,
    ) -> Result<Self, ConnectorInputError> {
        Self::with_runtime(
            binding,
            base_url,
            allowed_hosts,
            adapter,
            secret_resolver,
            ConnectorRuntime::default(),
        )
    }

    pub fn with_runtime(
        binding: EnterpriseBinding,
        base_url: &str,
        allowed_hosts: &[String],
        adapter: Arc<dyn EnterpriseAdapter>,
        secret_resolver: SecretResolver,
        runtime: ConnectorRuntime,
    ) -> Result<Self, ConnectorInputError> {
        let parsed = Url::parse(base_url).map_err(|_| {
            ConnectorInputError::Value(
                "base URL must be an explicitly allowed HTTPS origin".to_owned(),
            )
        })?;
        let hostname = match parsed.host() {
            Some(Host::Domain(domain)) => domain.to_owned(),
            Some(Host::Ipv4(v4)) => v4.to_string(),
            Some(Host::Ipv6(v6)) => v6.to_string(),
            None => {
                return Err(ConnectorInputError::Value(
                    "base URL must be an explicitly allowed HTTPS origin".to_owned(),
                ));
            }
        };
        if parsed.scheme() != "https"
            || !allowed_hosts.iter().any(|allowed| allowed == &hostname)
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !matches!(parsed.port(), None | Some(443))
        {
            return Err(ConnectorInputError::Value(
                "base URL must be an explicitly allowed HTTPS origin".to_owned(),
            ));
        }
        Ok(Self {
            binding,
            base_url: base_url.trim_end_matches('/').to_owned(),
            adapter,
            secret_resolver,
            transport: runtime.transport,
            clock: runtime.clock,
            sleeper: runtime.sleeper,
            binding_generation: None,
        })
    }

    pub fn binding(&self) -> &EnterpriseBinding {
        &self.binding
    }

    pub fn binding_generation(&self) -> Option<i64> {
        self.binding_generation
    }

    pub fn set_binding_generation(&mut self, generation: Option<i64>) {
        self.binding_generation = generation;
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn connector_id(&self) -> &'static str {
        self.adapter.connector_id()
    }

    pub fn authorize(
        &self,
        context: &EnterpriseReadContext,
    ) -> Result<(), EnterpriseConnectorError> {
        if context.tenant_id != self.binding.tenant_id
            || !self
                .binding
                .allowed_principals
                .contains(&context.principal_id)
        {
            return Err(EnterpriseConnectorError::new(
                ErrorCategory::Authorization,
                self.connector_id(),
                None,
            ));
        }
        Ok(())
    }

    pub fn evidence(
        &self,
        input: EvidenceInput<'_>,
        observed: DateTime<Utc>,
    ) -> Result<EnterpriseEvidence, ConnectorInputError> {
        build_evidence(self.connector_id(), &self.binding, input, observed)
    }

    pub fn normalize(
        &self,
        item: &Map<String, Value>,
        observed: DateTime<Utc>,
    ) -> Result<EnterpriseEvidence, ConnectorInputError> {
        self.adapter
            .normalize(&self.base_url, &self.binding, item, observed)
    }

    pub async fn read(
        &self,
        context: &EnterpriseReadContext,
    ) -> Result<EnterpriseReadResult, EnterpriseConnectorError> {
        self.read_with_cancel(context, &|| false).await
    }

    pub async fn read_with_cancel(
        &self,
        context: &EnterpriseReadContext,
        cancelled: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<EnterpriseReadResult, EnterpriseConnectorError> {
        self.authorize(context)?;
        if cancelled() {
            return Ok(EnterpriseReadResult {
                records: Vec::new(),
                complete: false,
                stopped_reason: StoppedReason::Cancelled,
                pages_read: 0,
                warnings: Vec::new(),
            });
        }
        let connector_id = self.connector_id();
        let started = self.clock.monotonic();
        let observed = self.clock.now();
        let mut records: Vec<EnterpriseEvidence> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors: HashSet<String> = HashSet::new();

        let mut headers = BTreeMap::new();
        headers.insert("Accept".to_owned(), "application/json".to_owned());
        headers.insert("Content-Type".to_owned(), "application/json".to_owned());
        let auth_headers = (self.secret_resolver)(&self.binding.credential_ref)
            .map_err(|_| {
                EnterpriseConnectorError::new(ErrorCategory::Authentication, connector_id, None)
            })
            .and_then(|secrets| {
                self.adapter.auth_headers(&secrets).map_err(|_| {
                    EnterpriseConnectorError::new(ErrorCategory::Authentication, connector_id, None)
                })
            })?;
        headers.extend(auth_headers);

        for page in 0..context.max_pages {
            if cancelled() {
                return Ok(EnterpriseReadResult {
                    records,
                    complete: false,
                    stopped_reason: StoppedReason::Cancelled,
                    pages_read: page,
                    warnings: Vec::new(),
                });
            }
            let page_size = 100.min(context.max_records.saturating_sub(records.len()));
            let page_state = PageState {
                started,
                observed,
                page,
                cursor: cursor.as_deref(),
                page_size,
                headers: &headers,
                cancelled,
            };
            let page_result = self.read_page(context, page_state, &mut records).await?;
            match page_result {
                PageStep::Stop(reason, pages_read) => {
                    return Ok(EnterpriseReadResult {
                        records,
                        complete: false,
                        stopped_reason: reason,
                        pages_read,
                        warnings: Vec::new(),
                    });
                }
                PageStep::Continue(None) => {
                    return Ok(EnterpriseReadResult {
                        records,
                        complete: true,
                        stopped_reason: StoppedReason::Complete,
                        pages_read: page + 1,
                        warnings: Vec::new(),
                    });
                }
                PageStep::Continue(Some(next_cursor)) => {
                    if records.len() >= context.max_records {
                        return Ok(EnterpriseReadResult {
                            records,
                            complete: false,
                            stopped_reason: StoppedReason::RecordLimit,
                            pages_read: page + 1,
                            warnings: Vec::new(),
                        });
                    }
                    let repeated = cursor_repeated(&next_cursor, &seen_cursors).map_err(|_| {
                        EnterpriseConnectorError::new(
                            ErrorCategory::SourceError,
                            connector_id,
                            None,
                        )
                    })?;
                    if repeated {
                        return Err(EnterpriseConnectorError::new(
                            ErrorCategory::SourceError,
                            connector_id,
                            None,
                        ));
                    }
                    seen_cursors.insert(next_cursor.clone());
                    cursor = Some(next_cursor);
                }
            }
        }

        Ok(EnterpriseReadResult {
            records,
            complete: false,
            stopped_reason: StoppedReason::PageLimit,
            pages_read: context.max_pages,
            warnings: Vec::new(),
        })
    }

    async fn read_page(
        &self,
        context: &EnterpriseReadContext,
        state: PageState<'_>,
        records: &mut Vec<EnterpriseEvidence>,
    ) -> Result<PageStep, EnterpriseConnectorError> {
        let connector_id = self.connector_id();
        let request = self
            .adapter
            .page_request(
                &self.base_url,
                &self.binding,
                state.cursor,
                state.page_size,
                state.headers,
                self.clock.now(),
            )
            .map_err(|err| map_input_error(err, connector_id))?;

        let mut last_response = None;
        let mut last_outcome = None;

        for attempt in 0..=context.max_retries {
            let remaining = context.timeout_seconds - (self.clock.monotonic() - state.started);
            if remaining <= 0.0 {
                return Ok(PageStep::Stop(StoppedReason::TimeLimit, state.page));
            }
            if (state.cancelled)() {
                return Ok(PageStep::Stop(StoppedReason::Cancelled, state.page));
            }
            let response = self
                .transport
                .send(request.clone(), remaining)
                .await
                .map_err(|err| map_transport_error(err, connector_id))?;
            if response.status == 200 {
                last_response = Some(response);
                break;
            }
            let outcome = http_outcome(
                i64::from(response.status),
                attempt as i64,
                context.max_retries as i64,
            )
            .map_err(|err| map_input_error(err, connector_id))?;
            if outcome != "retry" {
                last_outcome = Some(outcome);
                last_response = Some(response);
                break;
            }
            let delay = retry_delay(&response.headers, attempt as i64, self.clock.now())
                .map_err(|err| map_input_error(err, connector_id))?;
            let remaining = context.timeout_seconds - (self.clock.monotonic() - state.started);
            if delay >= remaining {
                return Ok(PageStep::Stop(StoppedReason::TimeLimit, state.page));
            }
            self.sleeper.sleep(delay).await;
            last_outcome = Some(outcome);
            last_response = Some(response);
        }

        if self.clock.monotonic() - state.started >= context.timeout_seconds {
            return Ok(PageStep::Stop(StoppedReason::TimeLimit, state.page + 1));
        }
        if (state.cancelled)() {
            return Ok(PageStep::Stop(StoppedReason::Cancelled, state.page + 1));
        }

        let response = last_response.ok_or_else(|| {
            EnterpriseConnectorError::new(ErrorCategory::SourceError, connector_id, None)
        })?;
        if response.status != 200 {
            let category = last_outcome
                .as_deref()
                .and_then(|value| ErrorCategory::from_str(value).ok())
                .unwrap_or(ErrorCategory::SourceError);
            return Err(EnterpriseConnectorError::new(
                category,
                connector_id,
                Some(response.status),
            ));
        }

        let (items, next_cursor) = self
            .adapter
            .parse_page(response.payload.as_ref())
            .map_err(|err| map_input_error(err, connector_id))?;

        for (index, item) in items.iter().enumerate() {
            if index % 64 == 0 && (state.cancelled)() {
                return Ok(PageStep::Stop(StoppedReason::Cancelled, state.page + 1));
            }
            if self.clock.monotonic() - state.started >= context.timeout_seconds {
                return Ok(PageStep::Stop(StoppedReason::TimeLimit, state.page + 1));
            }
            if records.len() >= context.max_records {
                return Ok(PageStep::Stop(StoppedReason::RecordLimit, state.page + 1));
            }
            let evidence = self
                .adapter
                .normalize(&self.base_url, &self.binding, item, state.observed)
                .map_err(|err| map_input_error(err, connector_id))?;
            records.push(evidence);
        }

        if self.clock.monotonic() - state.started >= context.timeout_seconds {
            return Ok(PageStep::Stop(StoppedReason::TimeLimit, state.page + 1));
        }
        if (state.cancelled)() {
            return Ok(PageStep::Stop(StoppedReason::Cancelled, state.page + 1));
        }
        Ok(PageStep::Continue(next_cursor))
    }
}

struct PageState<'a> {
    started: f64,
    observed: DateTime<Utc>,
    page: usize,
    cursor: Option<&'a str>,
    page_size: usize,
    headers: &'a BTreeMap<String, String>,
    cancelled: &'a (dyn Fn() -> bool + Send + Sync),
}

enum PageStep {
    Stop(StoppedReason, usize),
    Continue(Option<String>),
}

fn map_transport_error(err: TransportError, connector_id: &str) -> EnterpriseConnectorError {
    let category = match err {
        TransportError::Timeout(_) => ErrorCategory::Timeout,
        TransportError::Unavailable(_) => ErrorCategory::Unavailable,
        TransportError::InvalidOrigin(_)
        | TransportError::SsrfBlocked(_)
        | TransportError::ResponseTooLarge
        | TransportError::InvalidJson => ErrorCategory::SourceError,
    };
    EnterpriseConnectorError::new(category, connector_id, None)
}

fn map_input_error(err: ConnectorInputError, connector_id: &str) -> EnterpriseConnectorError {
    let category = match err {
        ConnectorInputError::Unsupported(_) => ErrorCategory::Unsupported,
        _ => ErrorCategory::SourceError,
    };
    EnterpriseConnectorError::new(category, connector_id, None)
}
