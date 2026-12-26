use std::sync::Arc;

use async_trait::async_trait;
use dataviz_service_catalog::{
    CONNECTOR_CREDENTIAL_INVALID, ConnectorCredentialService, ConnectorFactory,
    REFRESH_CONNECTOR_UNRESOLVED, ResolvedConnector,
};
use dataviz_service_connectors::{
    ConnectorRuntime, CredentialRef, EnterpriseBinding, EnterpriseConnector,
    EnterpriseConnectorError, EnterpriseReadContext as ConnectorReadContext, ErrorCategory,
    build_connector_from_token,
};
use dataviz_service_core::{ServiceError, ServiceResult};
use dataviz_service_insight::{
    ConnectorResolver, EnterpriseBindingInfo, EnterpriseConnectorPort, EnterpriseEvidenceRecord,
    EnterpriseReadContext as InsightReadContext, EnterpriseReadResult as InsightReadResult,
    RefreshCheckpointWriter,
};
use serde_json::json;

const DEFAULT_TIMEOUT_SECONDS: f64 = 30.0;
const DEFAULT_MAX_RETRIES: usize = 2;

fn map_connector_error(error: EnterpriseConnectorError) -> ServiceError {
    let status = match error.category {
        ErrorCategory::InvalidRequest | ErrorCategory::Unsupported => 400,
        ErrorCategory::Authentication => 401,
        ErrorCategory::Authorization => 403,
        ErrorCategory::NotFound => 404,
        ErrorCategory::Cancelled => 409,
        ErrorCategory::RateLimited => 429,
        ErrorCategory::SourceError => 502,
        ErrorCategory::Unavailable => 503,
        ErrorCategory::Timeout => 504,
    };
    let code = match error.category {
        ErrorCategory::InvalidRequest => "CONNECTOR_INVALID_REQUEST",
        ErrorCategory::Authentication => "CONNECTOR_AUTH_FAILED",
        ErrorCategory::Authorization => "ACCESS_DENIED",
        ErrorCategory::NotFound => "RESOURCE_NOT_FOUND",
        ErrorCategory::Unsupported => "CONNECTOR_UNSUPPORTED",
        ErrorCategory::RateLimited => "CONNECTOR_RATE_LIMITED",
        ErrorCategory::Timeout => "CONNECTOR_TIMEOUT",
        ErrorCategory::Cancelled => "CONNECTOR_CANCELLED",
        ErrorCategory::Unavailable => "CONNECTOR_UNAVAILABLE",
        ErrorCategory::SourceError => "CONNECTOR_SOURCE_ERROR",
    };
    ServiceError::new(error.to_string(), status, code)
}

fn convert_binding(resolved: &ResolvedConnector) -> ServiceResult<EnterpriseBinding> {
    let credential_ref =
        CredentialRef::new(resolved.binding.credential_ref.name.clone()).map_err(|_| {
            ServiceError::new(
                "The stored connector credential cannot be used with the configured key.",
                409,
                CONNECTOR_CREDENTIAL_INVALID,
            )
        })?;
    EnterpriseBinding::new(
        resolved.binding.tenant_id.clone(),
        resolved.binding.source_id.clone(),
        credential_ref,
        resolved.binding.allowed_principals.clone(),
        resolved.binding.scope.clone(),
        resolved.binding.ttl_seconds,
    )
    .map_err(|_| {
        ServiceError::new(
            "The stored connector credential cannot be used with the configured key.",
            409,
            CONNECTOR_CREDENTIAL_INVALID,
        )
    })
}

fn build_from_resolved(
    resolved: ResolvedConnector,
    runtime: ConnectorRuntime,
) -> ServiceResult<EnterpriseConnector> {
    let binding = convert_binding(&resolved)?;
    let generation = Some(resolved.binding_generation);
    build_connector_from_token(
        binding,
        resolved.base_url,
        resolved.allowed_hosts,
        resolved.token,
        runtime,
        generation,
    )
    .map_err(|_| {
        ServiceError::new(
            "The stored connector credential cannot be used with the configured key.",
            409,
            CONNECTOR_CREDENTIAL_INVALID,
        )
    })
}

pub struct EnterpriseConnectorAdapter {
    connector: EnterpriseConnector,
    binding_info: EnterpriseBindingInfo,
}

impl EnterpriseConnectorAdapter {
    pub fn new(connector: EnterpriseConnector) -> Self {
        let binding = connector.binding();
        let binding_info = EnterpriseBindingInfo {
            tenant_id: binding.tenant_id.clone(),
            source_id: binding.source_id.clone(),
            allowed_principals: binding.allowed_principals.clone(),
            scope: binding.scope.clone(),
            ttl_seconds: binding.ttl_seconds,
        };
        Self {
            connector,
            binding_info,
        }
    }
}

#[async_trait]
impl EnterpriseConnectorPort for EnterpriseConnectorAdapter {
    fn binding(&self) -> &EnterpriseBindingInfo {
        &self.binding_info
    }

    fn binding_generation(&self) -> Option<i64> {
        self.connector.binding_generation()
    }

    async fn read(
        &self,
        context: InsightReadContext,
        checkpoint: Option<Arc<dyn RefreshCheckpointWriter>>,
    ) -> ServiceResult<InsightReadResult> {
        let read_context = ConnectorReadContext::with_budgets(
            context.tenant_id,
            context.principal_id,
            context.max_records,
            context.max_pages,
            DEFAULT_TIMEOUT_SECONDS,
            DEFAULT_MAX_RETRIES,
        )
        .map_err(|err| ServiceError::bad_request(err.message))?;
        let outcome = match checkpoint.as_deref() {
            Some(writer) => {
                let cancelled = || writer.is_cancelled();
                self.connector
                    .read_with_cancel(&read_context, &cancelled)
                    .await
            }
            None => self.connector.read(&read_context).await,
        }
        .map_err(map_connector_error)?;
        let records = outcome
            .records
            .into_iter()
            .map(|record| EnterpriseEvidenceRecord {
                tenant_id: record.tenant_id,
                source_id: record.source_id,
                connector_id: record.connector_id,
                record_id: record.record_id,
                kind: record.kind.as_str().to_owned(),
                title: record.title,
                text: record.text,
                source_url: record.source_url,
                observed_at: record.observed_at,
                source_updated_at: record.source_updated_at,
                expires_at: record.expires_at,
                allowed_principals: record.allowed_principals,
                scope: record.scope,
                content_hash: record.content_hash,
            })
            .collect();
        let stopped_reason = outcome.stopped_reason.as_str().to_owned();
        if let Some(writer) = checkpoint {
            writer
                .write(&json!({
                    "stage": "read",
                    "source_id": self.binding_info.source_id,
                    "complete": outcome.complete,
                    "stopped_reason": stopped_reason,
                    "pages_read": outcome.pages_read,
                }))
                .await?;
        }
        Ok(InsightReadResult {
            records,
            complete: outcome.complete,
            stopped_reason,
            pages_read: outcome.pages_read,
            warnings: outcome.warnings,
        })
    }
}

pub struct StoredConnectorFactory {
    runtime: ConnectorRuntime,
}

impl Default for StoredConnectorFactory {
    fn default() -> Self {
        Self::new(ConnectorRuntime::default())
    }
}

impl StoredConnectorFactory {
    pub fn new(runtime: ConnectorRuntime) -> Self {
        Self { runtime }
    }
}

impl ConnectorFactory<Arc<dyn EnterpriseConnectorPort>> for StoredConnectorFactory {
    fn build(
        &self,
        resolved: ResolvedConnector,
    ) -> ServiceResult<Arc<dyn EnterpriseConnectorPort>> {
        let connector = build_from_resolved(resolved, self.runtime.clone())?;
        Ok(Arc::new(EnterpriseConnectorAdapter::new(connector)))
    }
}

pub struct StoredCredentialConnectorResolver {
    credentials: Arc<ConnectorCredentialService>,
    factory: StoredConnectorFactory,
}

impl StoredCredentialConnectorResolver {
    pub fn new(credentials: Arc<ConnectorCredentialService>) -> Self {
        Self {
            credentials,
            factory: StoredConnectorFactory::default(),
        }
    }

    pub fn with_runtime(
        credentials: Arc<ConnectorCredentialService>,
        runtime: ConnectorRuntime,
    ) -> Self {
        Self {
            credentials,
            factory: StoredConnectorFactory::new(runtime),
        }
    }
}

#[async_trait]
impl ConnectorResolver for StoredCredentialConnectorResolver {
    async fn resolve(
        &self,
        tenant_id: &str,
        project_id: &str,
        source_id: &str,
    ) -> ServiceResult<Arc<dyn EnterpriseConnectorPort>> {
        self.credentials
            .resolve_with(&self.factory, tenant_id, project_id, source_id)
            .await
    }
}

pub struct UnresolvedEnterpriseConnectorResolver;

impl Default for UnresolvedEnterpriseConnectorResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl UnresolvedEnterpriseConnectorResolver {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl ConnectorResolver for UnresolvedEnterpriseConnectorResolver {
    async fn resolve(
        &self,
        _tenant_id: &str,
        _project_id: &str,
        _source_id: &str,
    ) -> ServiceResult<Arc<dyn EnterpriseConnectorPort>> {
        Err(ServiceError::new(
            "Enterprise source credentials are not resolvable yet.",
            409,
            REFRESH_CONNECTOR_UNRESOLVED,
        ))
    }
}
