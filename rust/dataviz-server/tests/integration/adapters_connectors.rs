use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use dataviz_server::adapters::{
    StoredCredentialConnectorResolver, UnresolvedEnterpriseConnectorResolver,
};
use dataviz_service_catalog::{
    ConnectorCredentialSecret, ConnectorCredentialService, CredentialCipher,
    InMemoryDurableBindingRecords,
};
use dataviz_service_connectors::{
    Clock, ConnectorRuntime, HttpRequest, HttpResponse, HttpTransport, Sleeper, TransportError,
};
use dataviz_service_insight::{ConnectorResolver, EnterpriseReadContext, RefreshCheckpointWriter};
use serde_json::{Value, json};

struct FixedClock {
    now: DateTime<Utc>,
}

impl Clock for FixedClock {
    fn monotonic(&self) -> f64 {
        0.0
    }

    fn now(&self) -> DateTime<Utc> {
        self.now
    }
}

struct NoopSleeper;

#[async_trait]
impl Sleeper for NoopSleeper {
    async fn sleep(&self, _seconds: f64) {}
}

struct StubTransport;

#[async_trait]
impl HttpTransport for StubTransport {
    async fn send(
        &self,
        _request: HttpRequest,
        _timeout_seconds: f64,
    ) -> Result<HttpResponse, TransportError> {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_owned(), "application/json".to_owned());
        Ok(HttpResponse::new(
            200,
            Some(json!({
                "issues": [
                    {
                        "key": "DV-1",
                        "fields": {
                            "summary": "Verify adapter",
                            "project": {"key": "DV"},
                            "status": {"name": "Open"},
                            "updated": "2026-05-01T10:00:00+00:00",
                            "description": "Connector integration check"
                        }
                    }
                ],
                "isLast": true
            })),
            headers,
        ))
    }
}

struct RecordingCheckpoint {
    cancelled: bool,
    writes: Mutex<Vec<Value>>,
}

#[async_trait]
impl RefreshCheckpointWriter for RecordingCheckpoint {
    async fn write(&self, payload: &Value) -> dataviz_service_core::ServiceResult<()> {
        self.writes.lock().unwrap().push(payload.clone());
        Ok(())
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

fn test_runtime() -> ConnectorRuntime {
    ConnectorRuntime {
        transport: Arc::new(StubTransport),
        clock: Arc::new(FixedClock {
            now: Utc.with_ymd_and_hms(2026, 5, 1, 12, 0, 0).unwrap(),
        }),
        sleeper: Arc::new(NoopSleeper),
    }
}

#[tokio::test]
async fn stored_credential_resolver_forwards_generation_and_checkpoint() {
    let mut keys = BTreeMap::new();
    keys.insert("primary".to_owned(), vec![9u8; 32]);
    let cipher = CredentialCipher::new(keys, "primary").unwrap();
    let store = Arc::new(InMemoryDurableBindingRecords::new());
    let service = Arc::new(ConnectorCredentialService::new(store, Some(cipher)));
    let secret = ConnectorCredentialSecret::validate(&json!({
        "base_url": "https://jira.example.com",
        "allowed_principals": ["alice"],
        "scope": "DV",
        "ttl_seconds": 300,
        "auth_kind": "token_ref",
        "token": "top-secret-token"
    }))
    .unwrap();
    service
        .save("tenant-a", "alice", "proj-1", "jira", &secret)
        .await
        .unwrap();

    let resolver = StoredCredentialConnectorResolver::with_runtime(service, test_runtime());
    let port = resolver
        .resolve("tenant-a", "proj-1", "jira")
        .await
        .unwrap();
    assert_eq!(port.binding().tenant_id, "tenant-a");
    assert_eq!(port.binding().source_id, "jira");
    assert_eq!(port.binding_generation(), Some(1));

    let checkpoint = Arc::new(RecordingCheckpoint {
        cancelled: false,
        writes: Mutex::new(Vec::new()),
    });
    let result = port
        .read(
            EnterpriseReadContext::new("tenant-a", "alice"),
            Some(checkpoint.clone()),
        )
        .await
        .unwrap();
    assert!(result.complete);
    assert_eq!(result.stopped_reason, "complete");
    assert_eq!(result.pages_read, 1);
    assert_eq!(result.records.len(), 1);
    assert_eq!(result.records[0].record_id, "DV-1");
    assert_eq!(checkpoint.writes.lock().unwrap().len(), 1);

    let cancelled = Arc::new(RecordingCheckpoint {
        cancelled: true,
        writes: Mutex::new(Vec::new()),
    });
    let stopped = port
        .read(
            EnterpriseReadContext::new("tenant-a", "alice"),
            Some(cancelled),
        )
        .await
        .unwrap();
    assert!(!stopped.complete);
    assert_eq!(stopped.stopped_reason, "cancelled");
    assert!(stopped.records.is_empty());
}

#[tokio::test]
async fn unresolved_resolver_returns_expected_409_code() {
    let resolver = UnresolvedEnterpriseConnectorResolver::new();
    let err = match resolver.resolve("tenant-a", "proj-1", "jira").await {
        Ok(_) => panic!("expected unresolved error"),
        Err(err) => err,
    };
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "REFRESH_CONNECTOR_UNRESOLVED");
}
