use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};

use dataviz_service_connectors::{
    BuildConnectorParams, Clock, ConnectorRuntime, CredentialRef, DatadogAdapter, DynatraceAdapter,
    EnterpriseAdapter, EnterpriseBinding, EnterpriseConnector, EnterpriseConnectorError,
    EnterpriseReadContext, ErrorCategory, EvidenceKind, GoogleWorkspaceAdapter, HttpRequest,
    HttpResponse, HttpTransport, JiraAdapter, Microsoft365Adapter, NotionAdapter,
    SUPPORTED_ADAPTER_IDS, SecretResolver, Sleeper, StoppedReason, TransportError, TrelloAdapter,
    adapter_for, build_connector, build_connector_from_token, cursor_repeated,
    cursor_repeated_bytes, form_urlencode, header_positions, http_outcome, percent_encode,
    resource_id, retry_delay, rich_text,
};

fn fixed_now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-08T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn ops_now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-02T08:14:25.054321Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn binding(source_id: &str, scope: &str) -> EnterpriseBinding {
    EnterpriseBinding::default_ttl(
        "tenant-a",
        source_id,
        CredentialRef::new("refs/source").unwrap(),
        vec!["alice".to_owned()],
        scope,
    )
    .unwrap()
}

fn context() -> EnterpriseReadContext {
    EnterpriseReadContext::new("tenant-a", "alice").unwrap()
}

fn issue(key: &str, project: &str) -> serde_json::Map<String, Value> {
    json!({
        "key": key,
        "fields": {
            "summary": "CPU regression",
            "project": { "key": project },
            "status": { "name": "Open" },
            "updated": "2026-10-08T11:00:00Z",
            "description": { "content": [{ "text": "latency rose 20%" }] },
            "issuelinks": [],
        }
    })
    .as_object()
    .unwrap()
    .clone()
}

struct FakeClock {
    monotonic: Mutex<f64>,
    now: Mutex<DateTime<Utc>>,
}

impl FakeClock {
    fn new(now: DateTime<Utc>) -> Self {
        Self {
            monotonic: Mutex::new(0.0),
            now: Mutex::new(now),
        }
    }

    fn advance(&self, seconds: f64) {
        *self.monotonic.lock().unwrap() += seconds;
    }
}

impl Clock for FakeClock {
    fn monotonic(&self) -> f64 {
        *self.monotonic.lock().unwrap()
    }

    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }
}

struct RecordingSleeper {
    delays: Mutex<Vec<f64>>,
    clock: Option<Arc<FakeClock>>,
}

impl RecordingSleeper {
    fn new(clock: Option<Arc<FakeClock>>) -> Self {
        Self {
            delays: Mutex::new(Vec::new()),
            clock,
        }
    }

    fn recorded(&self) -> Vec<f64> {
        self.delays.lock().unwrap().clone()
    }
}

#[async_trait]
impl Sleeper for RecordingSleeper {
    async fn sleep(&self, seconds: f64) {
        self.delays.lock().unwrap().push(seconds);
        if let Some(clock) = &self.clock {
            clock.advance(seconds);
        }
    }
}

struct FixtureTransport {
    responses: Mutex<Vec<Result<HttpResponse, TransportError>>>,
    requests: Mutex<Vec<(HttpRequest, f64)>>,
}

impl FixtureTransport {
    fn ok_responses(responses: Vec<HttpResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into_iter().map(Ok).collect()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn scripted(responses: Vec<Result<HttpResponse, TransportError>>) -> Self {
        Self {
            responses: Mutex::new(responses),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn recorded(&self) -> Vec<(HttpRequest, f64)> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl HttpTransport for FixtureTransport {
    async fn send(
        &self,
        request: HttpRequest,
        timeout_seconds: f64,
    ) -> Result<HttpResponse, TransportError> {
        self.requests
            .lock()
            .unwrap()
            .push((request, timeout_seconds));
        let mut queue = self.responses.lock().unwrap();
        assert!(!queue.is_empty(), "fixture transport ran out of responses");
        queue.remove(0)
    }
}

fn secret_resolver() -> SecretResolver {
    Arc::new(|_| {
        let mut map = BTreeMap::new();
        map.insert("token".to_owned(), "synthetic-token".to_owned());
        map.insert("api_key".to_owned(), "synthetic-key".to_owned());
        map.insert("app_key".to_owned(), "synthetic-app".to_owned());
        Ok(map)
    })
}

fn make_connector(
    adapter: Arc<dyn EnterpriseAdapter>,
    source_binding: EnterpriseBinding,
    transport: Arc<dyn HttpTransport>,
    clock: Arc<FakeClock>,
    sleeper: Arc<RecordingSleeper>,
) -> EnterpriseConnector {
    EnterpriseConnector::with_runtime(
        source_binding,
        "https://source.example",
        &["source.example".to_owned()],
        adapter,
        secret_resolver(),
        ConnectorRuntime {
            transport,
            clock,
            sleeper,
        },
    )
    .unwrap()
}

#[test]
fn runtime_bridge_helpers_match_python_tests() {
    let keys = vec![
        "Host".to_owned(),
        "X-Test".to_owned(),
        "HOST".to_owned(),
        "Accept".to_owned(),
    ];
    assert_eq!(header_positions(&keys, "host").unwrap(), vec![0, 2]);
    assert!(header_positions(&keys, "Host").unwrap().is_empty());
    assert_eq!(
        header_positions(&["Accept".to_owned()], "retry-after").unwrap(),
        Vec::<usize>::new()
    );

    let now = ops_now();
    let headers = |k: &str, v: &str| {
        let mut map = BTreeMap::new();
        map.insert(k.to_owned(), v.to_owned());
        map
    };

    assert_eq!(
        retry_delay(&headers("Retry-After", "2.5"), 1, now).unwrap(),
        2.5
    );
    let zero = retry_delay(&headers("Retry-After", "-0.0"), 1, now).unwrap();
    assert_eq!(zero, 0.0);
    assert_eq!(zero.signum(), 1.0);
    assert!(zero.is_sign_positive());
    assert_eq!(
        retry_delay(&headers("Retry-After", "-5"), 1, now).unwrap(),
        0.0
    );
    assert_eq!(
        retry_delay(&headers("Retry-After", "not-a-date"), 3, now).unwrap(),
        8.0
    );
    assert_eq!(retry_delay(&BTreeMap::new(), 2, now).unwrap(), 1.0);
    assert_eq!(
        retry_delay(&headers("Retry-After", "inf"), 1, now).unwrap(),
        f64::INFINITY
    );
    assert_eq!(
        retry_delay(&headers("Retry-After", "nan"), 1, now).unwrap(),
        0.0
    );
    let http_date_delay = retry_delay(
        &headers("retry-after", "Mon, 02 Nov 2026 08:14:30 GMT"),
        1,
        now,
    )
    .unwrap();
    assert!((http_date_delay - 4.945_679).abs() < 1e-6);
    assert_eq!(
        retry_delay(&headers("Retry-After", "invalid"), 1024, now),
        Err(dataviz_service_connectors::ConnectorInputError::Overflow(
            "int too large to convert to float".to_owned()
        ))
    );
    assert_eq!(
        retry_delay(&headers("Retry-After", "invalid"), -1, now).unwrap(),
        0.5
    );

    assert_eq!(http_outcome(429, 0, 2).unwrap(), "retry");
    assert_eq!(http_outcome(503, 1, 2).unwrap(), "retry");
    assert_eq!(http_outcome(429, 2, 2).unwrap(), "rate_limited");
    assert_eq!(http_outcome(401, 0, 3).unwrap(), "authentication");
    assert_eq!(http_outcome(403, 0, 3).unwrap(), "authorization");
    assert_eq!(http_outcome(404, 0, 3).unwrap(), "not_found");
    assert_eq!(http_outcome(500, 0, 3).unwrap(), "source_error");
    assert_eq!(http_outcome(502, 300, 301).unwrap(), "retry");

    let mut seen = HashSet::new();
    seen.insert("page-1".to_owned());
    assert!(cursor_repeated("page-1", &seen).unwrap());
    assert!(!cursor_repeated("page-2", &seen).unwrap());

    let surrogate_bytes: &[u8] = b"\xe9\x9b\xaa-\xed\xa0\x80";
    assert!(cursor_repeated_bytes(surrogate_bytes, &[b"page-1", surrogate_bytes]).unwrap());
    assert!(!cursor_repeated_bytes(b"page-2", &[b"page-1", surrogate_bytes]).unwrap());
}

#[test]
fn encoding_resource_id_and_rich_text_match_python() {
    assert_eq!(resource_id("a_b-.,").unwrap(), "a_b-.%2C");
    assert!(resource_id("..").is_err());
    assert!(resource_id(".").is_err());
    assert!(resource_id("a/b").is_err());
    assert_eq!(percent_encode("a_b-.,"), "a_b-.%2C");
    assert_eq!(
        form_urlencode(&[
            (
                "q".to_owned(),
                "'folder-1' in parents and trashed = false".to_owned()
            ),
            ("pageSize".to_owned(), "50".to_owned()),
        ]),
        "q=%27folder-1%27+in+parents+and+trashed+%3D+false&pageSize=50"
    );

    let sample = json!([
        { "text": "a" },
        { "plain_text": "", "content": ["ignored"] },
        "雪"
    ]);
    assert_eq!(rich_text(&sample, 0), "a 雪");
    assert_eq!(rich_text(&json!("too deep"), 13), "");
}

#[test]
fn constructor_and_secret_redaction() {
    let valid_binding = binding("jira", "OPS");
    let hosts = vec!["source.example".to_owned()];
    for bad_url in [
        "http://source.example",
        "https://other.example",
        "https://user:pass@source.example",
        "https://source.example?a=1",
        "https://source.example#frag",
        "https://source.example:8443",
    ] {
        let res = EnterpriseConnector::with_runtime(
            valid_binding.clone(),
            bad_url,
            &hosts,
            Arc::new(JiraAdapter),
            secret_resolver(),
            ConnectorRuntime {
                transport: Arc::new(FixtureTransport::ok_responses(vec![])),
                clock: Arc::new(FakeClock::new(fixed_now())),
                sleeper: Arc::new(RecordingSleeper::new(None)),
            },
        );
        assert!(res.is_err(), "{bad_url}");
    }

    let err = EnterpriseConnectorError::new(ErrorCategory::RateLimited, "jira", Some(429));
    assert_eq!(err.to_string(), "jira: rate_limited (HTTP 429)");
    let err_no_status = EnterpriseConnectorError::new(ErrorCategory::Authorization, "jira", None);
    assert_eq!(err_no_status.to_string(), "jira: authorization");

    let mut headers = BTreeMap::new();
    headers.insert("Authorization".to_owned(), "Bearer top-secret".to_owned());
    let req = HttpRequest::new("GET", "https://source.example/api", headers, None);
    assert!(!format!("{req:?}").contains("top-secret"));
    let mut resp_headers = BTreeMap::new();
    resp_headers.insert("Set-Cookie".to_owned(), "session=super-secret".to_owned());
    let resp = HttpResponse::new(200, Some(json!({"secret": "hidden"})), resp_headers);
    let debug = format!("{resp:?}");
    assert!(!debug.contains("super-secret"));
    assert!(!debug.contains("hidden"));
}

#[test]
fn contract_validation_enforces_python_rules() {
    assert!(CredentialRef::new("").is_err());
    assert!(CredentialRef::new("bad:ref").is_err());
    assert!(CredentialRef::new("refs/source_1.0-ok").is_ok());

    assert!(
        EnterpriseBinding::new(
            "",
            "jira",
            CredentialRef::new("r").unwrap(),
            vec!["a".into()],
            "OPS",
            1
        )
        .is_err()
    );
    assert!(
        EnterpriseBinding::new(
            "t",
            "jira",
            CredentialRef::new("r").unwrap(),
            vec![],
            "OPS",
            1
        )
        .is_err()
    );
    assert!(
        EnterpriseBinding::new(
            "t",
            "jira",
            CredentialRef::new("r").unwrap(),
            vec!["a".into()],
            "OPS",
            0
        )
        .is_err()
    );

    assert!(EnterpriseReadContext::with_budgets("t", "a", 0, 1, 1.0, 0).is_err());
    assert!(EnterpriseReadContext::with_budgets("t", "a", 1, 101, 1.0, 0).is_err());
    assert!(EnterpriseReadContext::with_budgets("t", "a", 1, 1, 121.0, 0).is_err());
    assert!(EnterpriseReadContext::with_budgets("t", "a", 1, 1, 1.0, 4).is_err());
}

#[tokio::test]
async fn jira_connector_read_and_scope_checks() {
    let clock = Arc::new(FakeClock::new(fixed_now()));
    let sleeper = Arc::new(RecordingSleeper::new(Some(clock.clone())));
    let transport = Arc::new(FixtureTransport::ok_responses(vec![HttpResponse::new(
        200,
        Some(json!({ "issues": [issue("OPS-1", "OPS")], "isLast": true })),
        BTreeMap::new(),
    )]));
    let conn = make_connector(
        Arc::new(JiraAdapter),
        binding("jira-a", "OPS"),
        transport.clone(),
        clock,
        sleeper,
    );
    let result = conn.read(&context()).await.unwrap();
    assert!(result.complete);
    assert_eq!(result.stopped_reason, StoppedReason::Complete);
    assert_eq!(result.pages_read, 1);
    assert_eq!(result.records.len(), 1);
    let rec = &result.records[0];
    assert_eq!(rec.record_id, "OPS-1");
    assert_eq!(rec.kind, EvidenceKind::Document);
    assert_eq!(
        rec.text,
        "CPU regression\nstatus: Open\nlatency rose 20%\nrelated issues: "
    );
    assert_eq!(rec.source_url, "https://source.example/browse/OPS-1");
    assert_eq!(
        rec.content_hash,
        "fd7e97adc569d9df9a81eae21d4385c62dd6d5d34830a3d95ba0bcd43a0b9b85"
    );
    assert_eq!(rec.expires_at, fixed_now() + TimeDelta::seconds(300));

    let sent = transport.recorded();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0.method, "POST");
    assert_eq!(
        sent[0].0.url,
        "https://source.example/rest/api/3/search/jql"
    );
    assert_eq!(
        sent[0].0.headers.get("Authorization").map(String::as_str),
        Some("Bearer synthetic-token")
    );

    assert!(
        conn.normalize(&issue("OPS-2", "OTHER"), fixed_now())
            .is_err()
    );
    assert!(
        conn.normalize(&serde_json::Map::new(), fixed_now())
            .is_err()
    );
}

#[tokio::test]
async fn retry_backoff_exhaustion_and_time_limit() {
    let clock = Arc::new(FakeClock::new(fixed_now()));
    let sleeper = Arc::new(RecordingSleeper::new(Some(clock.clone())));
    let mut retry_headers = BTreeMap::new();
    retry_headers.insert("Retry-After".to_owned(), "2.5".to_owned());
    let transport = Arc::new(FixtureTransport::ok_responses(vec![
        HttpResponse::new(503, None, retry_headers),
        HttpResponse::new(
            200,
            Some(json!({ "issues": [issue("OPS-1", "OPS")], "isLast": true })),
            BTreeMap::new(),
        ),
    ]));
    let conn = make_connector(
        Arc::new(JiraAdapter),
        binding("jira", "OPS"),
        transport,
        clock.clone(),
        sleeper.clone(),
    );
    let result = conn.read(&context()).await.unwrap();
    assert!(result.complete);
    assert_eq!(sleeper.recorded(), vec![2.5]);

    let mut long_headers = BTreeMap::new();
    long_headers.insert("Retry-After".to_owned(), "999".to_owned());
    let sleeper_long = Arc::new(RecordingSleeper::new(Some(clock.clone())));
    let transport_long = Arc::new(FixtureTransport::ok_responses(vec![HttpResponse::new(
        429,
        None,
        long_headers,
    )]));
    let conn_long = make_connector(
        Arc::new(JiraAdapter),
        binding("jira", "OPS"),
        transport_long,
        clock.clone(),
        sleeper_long.clone(),
    );
    let limited = conn_long.read(&context()).await.unwrap();
    assert!(!limited.complete);
    assert_eq!(limited.stopped_reason, StoppedReason::TimeLimit);
    assert!(sleeper_long.recorded().is_empty());

    let sleeper_exhaust = Arc::new(RecordingSleeper::new(Some(clock.clone())));
    let transport_exhaust = Arc::new(FixtureTransport::ok_responses(vec![
        HttpResponse::new(429, None, BTreeMap::new()),
        HttpResponse::new(429, None, BTreeMap::new()),
        HttpResponse::new(429, None, BTreeMap::new()),
    ]));
    let conn_exhaust = make_connector(
        Arc::new(JiraAdapter),
        binding("jira", "OPS"),
        transport_exhaust,
        clock,
        sleeper_exhaust.clone(),
    );
    let err = conn_exhaust.read(&context()).await.unwrap_err();
    assert_eq!(err.category, ErrorCategory::RateLimited);
    assert_eq!(err.status, Some(429));
    assert_eq!(sleeper_exhaust.recorded(), vec![1.0, 1.0]);
}

#[tokio::test]
async fn auth_cancel_cursor_repeat_limits_and_transport_errors() {
    let clock = Arc::new(FakeClock::new(fixed_now()));
    let sleeper = Arc::new(RecordingSleeper::new(None));
    let resolver_called = Arc::new(Mutex::new(false));
    let called_flag = resolver_called.clone();
    let conn_unauth = EnterpriseConnector::with_runtime(
        binding("jira", "OPS"),
        "https://source.example",
        &["source.example".to_owned()],
        Arc::new(JiraAdapter),
        Arc::new(move |_| {
            *called_flag.lock().unwrap() = true;
            Ok(BTreeMap::new())
        }),
        ConnectorRuntime {
            transport: Arc::new(FixtureTransport::ok_responses(vec![])),
            clock: clock.clone(),
            sleeper: sleeper.clone(),
        },
    )
    .unwrap();
    let wrong_tenant = EnterpriseReadContext::new("other", "alice").unwrap();
    let auth_err = conn_unauth.read(&wrong_tenant).await.unwrap_err();
    assert_eq!(auth_err.category, ErrorCategory::Authorization);
    assert!(!*resolver_called.lock().unwrap());

    let cancelled = conn_unauth
        .read_with_cancel(&context(), &|| true)
        .await
        .unwrap();
    assert!(!cancelled.complete);
    assert_eq!(cancelled.stopped_reason, StoppedReason::Cancelled);
    assert_eq!(cancelled.pages_read, 0);

    let repeat_transport = Arc::new(FixtureTransport::ok_responses(vec![
        HttpResponse::new(
            200,
            Some(json!({ "issues": [issue("OPS-1", "OPS")], "nextPageToken": "same" })),
            BTreeMap::new(),
        ),
        HttpResponse::new(
            200,
            Some(json!({ "issues": [issue("OPS-2", "OPS")], "nextPageToken": "same" })),
            BTreeMap::new(),
        ),
    ]));
    let conn_repeat = make_connector(
        Arc::new(JiraAdapter),
        binding("jira", "OPS"),
        repeat_transport,
        clock.clone(),
        sleeper.clone(),
    );
    let err = conn_repeat.read(&context()).await.unwrap_err();
    assert_eq!(err.category, ErrorCategory::SourceError);

    let page_transport = Arc::new(FixtureTransport::ok_responses(vec![HttpResponse::new(
        200,
        Some(
            json!({ "issues": [issue("OPS-1", "OPS")], "isLast": false, "nextPageToken": "more" }),
        ),
        BTreeMap::new(),
    )]));
    let conn_page = make_connector(
        Arc::new(JiraAdapter),
        binding("jira", "OPS"),
        page_transport,
        clock.clone(),
        sleeper.clone(),
    );
    let ctx_one_page =
        EnterpriseReadContext::with_budgets("tenant-a", "alice", 10, 1, 30.0, 2).unwrap();
    let res_page = conn_page.read(&ctx_one_page).await.unwrap();
    assert!(!res_page.complete);
    assert_eq!(res_page.stopped_reason, StoppedReason::PageLimit);

    let error_cases = [
        (
            TransportError::Timeout("deadline".into()),
            ErrorCategory::Timeout,
        ),
        (
            TransportError::Unavailable("down".into()),
            ErrorCategory::Unavailable,
        ),
        (
            TransportError::SsrfBlocked("blocked".into()),
            ErrorCategory::SourceError,
        ),
        (TransportError::ResponseTooLarge, ErrorCategory::SourceError),
        (TransportError::InvalidJson, ErrorCategory::SourceError),
    ];
    for (transport_err, expected_cat) in error_cases {
        let failing = Arc::new(FixtureTransport::scripted(vec![Err(transport_err)]));
        let conn = make_connector(
            Arc::new(JiraAdapter),
            binding("jira", "OPS"),
            failing,
            clock.clone(),
            sleeper.clone(),
        );
        let err = conn.read(&context()).await.unwrap_err();
        assert_eq!(err.category, expected_cat);
    }
}

#[tokio::test]
async fn all_vendor_adapters_and_factory() {
    let clock = Arc::new(FakeClock::new(fixed_now()));
    let sleeper = Arc::new(RecordingSleeper::new(None));

    let dt_transport = Arc::new(FixtureTransport::ok_responses(vec![HttpResponse::new(
        200,
        Some(json!({
            "problems": [{
                "managementZones": [{ "id": "OPS" }],
                "problemId": "p_1",
                "title": "Incident",
                "status": "雪😀",
                "startTime": 1e-6,
            }]
        })),
        BTreeMap::new(),
    )]));
    let dt_conn = make_connector(
        Arc::new(DynatraceAdapter),
        binding("dynatrace", "OPS"),
        dt_transport.clone(),
        clock.clone(),
        sleeper.clone(),
    );
    let dt_res = dt_conn.read(&context()).await.unwrap();
    assert_eq!(
        dt_transport.recorded()[0]
            .0
            .headers
            .get("Authorization")
            .map(String::as_str),
        Some("Api-Token synthetic-token")
    );
    assert_eq!(dt_res.records[0].kind, EvidenceKind::Event);
    assert_eq!(
        dt_res.records[0].text,
        "Incident\n{\"status\": \"\\u96ea\\ud83d\\ude00\", \"severityLevel\": null, \"impactLevel\": null, \"startTime\": 1e-06, \"endTime\": null}"
    );
    assert_eq!(
        dt_res.records[0].content_hash,
        "06fd98c51d3e5acd7554c26aa3668816a95be481a134db2ddf0ccfd7233690a0"
    );

    let notion_transport = Arc::new(FixtureTransport::ok_responses(vec![HttpResponse::new(
        200,
        Some(json!({
            "results": [{
                "id": "block",
                "type": "paragraph",
                "paragraph": { "rich_text": [{ "plain_text": "Body" }] },
                "has_children": true,
            }],
            "has_more": false,
        })),
        BTreeMap::new(),
    )]));
    let notion_conn = make_connector(
        Arc::new(NotionAdapter),
        binding("notion", "page-id"),
        notion_transport.clone(),
        clock.clone(),
        sleeper.clone(),
    );
    let notion_res = notion_conn.read(&context()).await.unwrap();
    assert_eq!(
        notion_transport.recorded()[0]
            .0
            .headers
            .get("Notion-Version")
            .map(String::as_str),
        Some("2026-03-11")
    );
    assert_eq!(
        notion_res.records[0].text,
        "Body\n[child content not retrieved]"
    );

    let trello_transport = Arc::new(FixtureTransport::ok_responses(vec![
        HttpResponse::new(
            200,
            Some(json!([{
                "id": "act-1",
                "type": "commentCard",
                "date": "2026-10-08T10:00:00Z",
                "data": {
                    "board": { "id": "board-1" },
                    "card": { "name": "Fix CPU" },
                    "text": "Investigating",
                }
            }])),
            BTreeMap::new(),
        ),
        HttpResponse::new(200, Some(json!([])), BTreeMap::new()),
    ]));
    let trello_conn = make_connector(
        Arc::new(TrelloAdapter),
        binding("trello", "board-1"),
        trello_transport.clone(),
        clock.clone(),
        sleeper.clone(),
    );
    let trello_res = trello_conn.read(&context()).await.unwrap();
    assert_eq!(
        trello_transport.recorded()[0]
            .0
            .headers
            .get("Authorization")
            .map(String::as_str),
        Some(r#"OAuth oauth_consumer_key="synthetic-key", oauth_token="synthetic-token""#)
    );
    assert_eq!(trello_res.records[0].title, "Fix CPU");
    assert_eq!(
        trello_res.records[0].text,
        "commentCard\nFix CPU\nInvestigating"
    );

    let m365_transport = Arc::new(FixtureTransport::ok_responses(vec![HttpResponse::new(
        200,
        Some(json!({
            "value": [{
                "id": "item-1",
                "webUrl": "https://source.example/item/1",
                "lastModifiedDateTime": "2026-10-08T11:00:00Z",
                "fields": { "Title": "Q4 Plan", "Note": "雪", "Amount": 12.5 },
            }]
        })),
        BTreeMap::new(),
    )]));
    let m365_conn = make_connector(
        Arc::new(Microsoft365Adapter),
        binding("m365", "site-1/list-1"),
        m365_transport,
        clock.clone(),
        sleeper.clone(),
    );
    let m365_res = m365_conn.read(&context()).await.unwrap();
    assert_eq!(
        m365_res.records[0].text,
        r#"{"Amount": 12.5, "Note": "雪", "Title": "Q4 Plan"}"#
    );
    assert!(
        Microsoft365Adapter
            .page_request(
                "https://source.example",
                &binding("m365", "site-1/list-1"),
                Some("https://evil.example/v1.0/sites/site-1/lists/list-1/items"),
                10,
                &BTreeMap::new(),
                fixed_now(),
            )
            .is_err()
    );

    let gw_transport = Arc::new(FixtureTransport::ok_responses(vec![HttpResponse::new(
        200,
        Some(json!({
            "files": [{
                "id": "f1",
                "name": "Report",
                "mimeType": "application/pdf",
                "description": "Quarterly",
                "webViewLink": "https://drive.example/f1",
                "modifiedTime": "2026-10-08T09:00:00Z",
                "parents": ["folder-1"],
            }],
            "incompleteSearch": false,
        })),
        BTreeMap::new(),
    )]));
    let gw_conn = make_connector(
        Arc::new(GoogleWorkspaceAdapter),
        binding("gworkspace", "folder-1"),
        gw_transport,
        clock.clone(),
        sleeper.clone(),
    );
    let gw_res = gw_conn.read(&context()).await.unwrap();
    assert_eq!(gw_res.records[0].kind, EvidenceKind::Metadata);
    assert_eq!(gw_res.records[0].text, "Report\nQuarterly\napplication/pdf");

    let dd_transport = Arc::new(FixtureTransport::ok_responses(vec![HttpResponse::new(
        200,
        Some(json!({
            "data": {
                "attributes": {
                    "series": [{ "scope": "env:prod" }],
                    "times": [1000, 1060],
                    "values": [[1.5, null]],
                }
            }
        })),
        BTreeMap::new(),
    )]));
    let dd_conn = make_connector(
        Arc::new(DatadogAdapter),
        binding("datadog", "system.cpu.user|env:prod"),
        dd_transport.clone(),
        clock.clone(),
        sleeper.clone(),
    );
    let dd_res = dd_conn.read(&context()).await.unwrap();
    assert_eq!(
        dd_transport.recorded()[0]
            .0
            .headers
            .get("DD-API-KEY")
            .map(String::as_str),
        Some("synthetic-key")
    );
    assert_eq!(
        dd_transport.recorded()[0]
            .0
            .headers
            .get("DD-APPLICATION-KEY")
            .map(String::as_str),
        Some("synthetic-app")
    );
    assert_eq!(dd_res.records[0].kind, EvidenceKind::Metric);
    assert_eq!(dd_res.records[0].record_id, "system.cpu.user:0");
    assert_eq!(
        dd_res.records[0].text,
        r#"{"id": "0", "series": {"scope": "env:prod"}, "times": [1000, 1060], "values": [1.5, null]}"#
    );

    for id in SUPPORTED_ADAPTER_IDS {
        assert!(adapter_for(id).is_some(), "{id}");
    }
    assert!(adapter_for("unknown").is_none());

    let built = build_connector_from_token(
        binding("jira", "OPS"),
        "https://source.example".to_owned(),
        vec!["source.example".to_owned()],
        "tok".to_owned(),
        ConnectorRuntime {
            transport: Arc::new(FixtureTransport::ok_responses(vec![])),
            clock: clock.clone(),
            sleeper: sleeper.clone(),
        },
        Some(7),
    )
    .unwrap();
    assert_eq!(built.connector_id(), "jira");
    assert_eq!(built.binding_generation(), Some(7));

    let fallback = build_connector(BuildConnectorParams {
        binding: binding("custom", "scope-1"),
        base_url: "https://source.example".to_owned(),
        allowed_hosts: vec!["source.example".to_owned()],
        secret_resolver: secret_resolver(),
        runtime: ConnectorRuntime {
            transport: Arc::new(FixtureTransport::ok_responses(vec![])),
            clock,
            sleeper,
        },
        binding_generation: Some(2),
    })
    .unwrap();
    assert_eq!(fallback.connector_id(), "enterprise");
    assert_eq!(fallback.binding_generation(), Some(2));
    assert_eq!(
        fallback.read(&context()).await.unwrap_err().category,
        ErrorCategory::Unsupported
    );
}
