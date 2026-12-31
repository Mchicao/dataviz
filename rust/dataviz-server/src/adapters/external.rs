use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use dataviz_service_catalog::CredentialCipher;
use dataviz_service_connectors::{DnsResolver, SystemDnsResolver, check_ip_ssrf};
use dataviz_service_core::external_source::{ExternalSource, SourceOutcome, SourceServer};
use dataviz_service_core::{Principal, ServiceError, ServiceResult, TenantTransaction, Version};
use dataviz_service_http::{ExternalSourceService, TabularImport};
use dataviz_service_sources::{
    Endpoint, ImportFinalizer, ImportRequest, LoadLimits, Login, ManagedSourcesService,
    check_external_source, connector_available, load_external_source,
};
use dataviz_service_store::{ExternalSourceRecord, NewExternalSecret, PostgresStore};
use serde_json::{Value, json};

use super::sources::ImportGuardBridge;

const PRIVATE_HOSTS: &str = "DATAVIZ_SOURCE_PRIVATE_HOSTS";
const PLAINTEXT_HOSTS: &str = "DATAVIZ_SOURCE_PLAINTEXT_HOSTS";

fn fail<T>(status: u16, code: &str, message: &str) -> ServiceResult<T> {
    Err(ServiceError::new(message, status, code))
}

fn concerning(entity: &str, problem: ServiceError) -> ServiceError {
    if !problem.code.starts_with("EXTERNAL_SOURCE_") {
        return problem;
    }
    ServiceError {
        message: entity.to_owned(),
        correlation_id: String::new(),
        ..problem
    }
}

pub struct SourceNetwork {
    private: BTreeSet<String>,
    plaintext: BTreeSet<String>,
    resolver: Arc<dyn DnsResolver>,
}

impl SourceNetwork {
    pub fn new(private: &str, plaintext: &str, resolver: Arc<dyn DnsResolver>) -> Self {
        let hosts = |list: &str| {
            list.split(',')
                .map(|host| host.trim().to_ascii_lowercase())
                .filter(|host| !host.is_empty())
                .collect()
        };
        Self {
            private: hosts(private),
            plaintext: hosts(plaintext),
            resolver,
        }
    }

    pub fn from_environment() -> Self {
        let list = |name| std::env::var(name).unwrap_or_default();
        Self::new(
            &list(PRIVATE_HOSTS),
            &list(PLAINTEXT_HOSTS),
            Arc::new(SystemDnsResolver),
        )
    }

    pub async fn endpoint(&self, server: &SourceServer) -> ServiceResult<Endpoint> {
        let found: Vec<IpAddr> = match server.host.parse() {
            Ok(address) => vec![address],
            Err(_) => self
                .resolver
                .resolve(&server.host, server.port)
                .await
                .unwrap_or_default()
                .iter()
                .map(SocketAddr::ip)
                .collect(),
        };
        let private = self.private.contains(&server.host);
        if !private && found.iter().any(|address| check_ip_ssrf(*address).is_err()) {
            return fail(
                422,
                "EXTERNAL_SOURCE_PRIVATE_ADDRESS",
                "This server is on a private network that has not been allowed.",
            );
        }
        let Some(address) = found
            .iter()
            .find(|address| address.is_ipv4())
            .or(found.first())
        else {
            return fail(
                502,
                "EXTERNAL_SOURCE_UNREACHABLE",
                "The server name could not be found.",
            );
        };
        Ok(Endpoint {
            address: *address,
            encrypted: !(private && self.plaintext.contains(&server.host)),
        })
    }
}

struct LoadedMarker {
    key: String,
    rows: Value,
    skipped: Value,
    tenant: String,
    project: String,
    principal: String,
    entities: BTreeSet<String>,
}

#[async_trait]
impl ImportFinalizer for LoadedMarker {
    async fn finalize(
        &self,
        tx: &TenantTransaction,
        version: &Version,
        source_rows: Option<usize>,
    ) -> ServiceResult<()> {
        let Some(count) = source_rows else {
            return Ok(());
        };
        let result = json!({"version":version,"replayed":false,"source_rows":count,"target_rows":count,"rows":self.rows,"skipped_columns":self.skipped});
        let updated = tx.execute("UPDATE authoring_mutations SET external_load_result=$5 WHERE tenant_id=$1 AND project_id=$2 AND idempotency_key=$3 AND result_version_id=$4 AND external_load_result IS NULL", &[&self.tenant,&self.project,&self.key,&version.id,&result]).await?;
        if updated != 1 {
            return Err(ServiceError::internal("Missing external load mutation."));
        }
        for entity in &self.entities {
            tx.execute(
                "UPDATE external_sources SET loaded_at=now(),loaded_by=$4
                   WHERE tenant_id=$1 AND project_id=$2 AND entity=$3",
                &[&self.tenant, &self.project, entity, &self.principal],
            )
            .await?;
        }
        Ok(())
    }
}

pub struct ExternalSourcesAdapter {
    store: Arc<PostgresStore>,
    cipher: Option<CredentialCipher>,
    managed: Arc<ManagedSourcesService>,
    network: SourceNetwork,
    limits: LoadLimits,
}

struct Credentials {
    username: String,
    password: String,
}

fn describe(record: &ExternalSourceRecord) -> Value {
    let mut described = describe_outcome(record);
    let queries = record.source.code.queries.len();
    if queries > 0 {
        described["queries"] = json!(queries);
    }
    described
}

fn describe_outcome(record: &ExternalSourceRecord) -> Value {
    let entity = &record.source.entity;
    match &record.source.outcome {
        SourceOutcome::Unsupported { reason } => json!({
            "entity": entity,
            "status": "unsupported",
            "reason": reason,
        }),
        SourceOutcome::Ready { source } => {
            let server = &source.server;
            let status = if !connector_available(server.connector) {
                "connector_unavailable"
            } else if record.username.is_none() {
                "needs_login"
            } else if record.loaded_at.is_none() {
                "connected"
            } else {
                "loaded"
            };
            json!({
                "entity": entity,
                "status": status,
                "connector": server.connector.as_str(),
                "server": server.key(),
                "host": server.host,
                "port": server.port,
                "database": server.database,
                "username": record.username.as_deref().unwrap_or(&server.username),
                "custom_sql": source.relation.custom_sql(),
                "missing_columns": source.missing,
                "loaded_at": record.loaded_at,
                "loaded_rows": record.loaded_rows,
            })
        }
    }
}

impl ExternalSourcesAdapter {
    pub fn new(
        store: Arc<PostgresStore>,
        cipher: Option<CredentialCipher>,
        managed: Arc<ManagedSourcesService>,
        network: SourceNetwork,
    ) -> Self {
        Self {
            store,
            cipher,
            managed,
            network,
            limits: LoadLimits::default(),
        }
    }

    fn cipher(&self) -> ServiceResult<&CredentialCipher> {
        self.cipher.as_ref().ok_or_else(|| {
            ServiceError::new(
                "Credential storage is not configured.",
                503,
                "CONNECTOR_CREDENTIALS_UNAVAILABLE",
            )
        })
    }

    async fn ready(
        &self,
        p: &Principal,
        project: &str,
    ) -> ServiceResult<BTreeMap<String, ExternalSource>> {
        Ok(self
            .store
            .external_sources(&p.tenant_id, &p.id, project)
            .await?
            .into_iter()
            .filter_map(|record| match record.source.outcome {
                SourceOutcome::Ready { source } => Some((record.source.entity, source)),
                SourceOutcome::Unsupported { .. } => None,
            })
            .collect())
    }

    async fn credentials(
        &self,
        p: &Principal,
        project: &str,
        server: &SourceServer,
    ) -> ServiceResult<Credentials> {
        let key = server.key();
        let Some(secret) = self
            .store
            .external_secret(&p.tenant_id, &p.id, project, &key)
            .await?
        else {
            return fail(
                422,
                "EXTERNAL_SOURCE_LOGIN_REQUIRED",
                "Add the user name and password of this database first.",
            );
        };
        let unreadable = || {
            ServiceError::new(
                "The saved password cannot be read. Save it again.",
                422,
                "EXTERNAL_SOURCE_LOGIN_REQUIRED",
            )
        };
        let password = self
            .cipher()?
            .decrypt(
                &p.tenant_id,
                &secret_scope(project, &key),
                &secret.key_id,
                &secret.secret,
            )?
            .map_err(|_| unreadable())?;
        Ok(Credentials {
            username: secret.username,
            password: String::from_utf8(password).map_err(|_| unreadable())?,
        })
    }
}

fn secret_scope(project: &str, server_key: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(json!([project, server_key]).to_string());
    format!("external-source:{}", hex::encode(digest))
}

fn unknown(entity: &str) -> ServiceError {
    ServiceError::not_found("Data source", entity)
}

#[async_trait]
impl ExternalSourceService for ExternalSourcesAdapter {
    async fn list(&self, p: &Principal, project: &str) -> ServiceResult<Vec<Value>> {
        let records = self
            .store
            .external_sources(&p.tenant_id, &p.id, project)
            .await?;
        Ok(records.iter().map(describe).collect())
    }

    async fn warnings(&self, p: &Principal, project: &str) -> ServiceResult<Vec<Value>> {
        self.store
            .migration_warnings(&p.tenant_id, &p.id, project)
            .await
    }

    async fn queries(
        &self,
        p: &Principal,
        project: &str,
        entity: Option<&str>,
    ) -> ServiceResult<Vec<Value>> {
        let found: Vec<_> = self
            .store
            .external_sources(&p.tenant_id, &p.id, project)
            .await?
            .into_iter()
            .map(|record| record.source)
            .filter(|source| entity.is_none_or(|entity| source.entity == entity))
            .filter(|source| !source.code.is_empty())
            .map(|source| {
                json!({
                    "entity": source.entity,
                    "origins": source.code.origins,
                    "queries": source.code.queries,
                    "incomplete": source.code.incomplete,
                })
            })
            .collect();
        match entity {
            Some(entity) if found.is_empty() => Err(unknown(entity)),
            _ => Ok(found),
        }
    }

    async fn review_count(&self, p: &Principal, project: &str) -> ServiceResult<i64> {
        self.store
            .migration_review_count(&p.tenant_id, &p.id, project)
            .await
    }

    async fn advice(&self, p: &Principal, project: &str) -> ServiceResult<Vec<Value>> {
        let head = self
            .store
            .get_authoring_head(&p.tenant_id, project, false)
            .await?;
        let advice = dataviz_semantic_authoring::review(
            &head.semantic,
            &head.presentation,
            &head.interaction,
        );
        Ok(advice.iter().map(|advice| json!(advice)).collect())
    }

    async fn connect(
        &self,
        p: &Principal,
        project: &str,
        server: &str,
        username: &str,
        password: &str,
    ) -> ServiceResult<()> {
        let (key_id, secret) = self.cipher()?.encrypt(
            &p.tenant_id,
            &secret_scope(project, server),
            password.as_bytes(),
        )?;
        self.store
            .save_external_secret(
                &p.tenant_id,
                &p.id,
                project,
                NewExternalSecret {
                    server_key: server,
                    username,
                    key_id: &key_id,
                    secret: &secret,
                },
            )
            .await
    }

    async fn disconnect(&self, p: &Principal, project: &str, server: &str) -> ServiceResult<bool> {
        self.store
            .delete_external_secret(&p.tenant_id, &p.id, project, server)
            .await
    }

    async fn check(&self, p: &Principal, project: &str, entity: &str) -> ServiceResult<Value> {
        let mut sources = self.ready(p, project).await?;
        let source = sources.remove(entity).ok_or_else(|| unknown(entity))?;
        let credentials = self.credentials(p, project, &source.server).await?;
        let endpoint = self.network.endpoint(&source.server).await?;
        let skipped = check_external_source(
            &source,
            &endpoint,
            &Login {
                username: &credentials.username,
                password: &credentials.password,
            },
            &self.limits,
        )
        .await?;
        Ok(json!({"connected": true, "skipped_columns": skipped}))
    }

    async fn load(
        &self,
        import: TabularImport<'_>,
        entities: BTreeSet<String>,
    ) -> ServiceResult<Value> {
        let p = import.principal;
        let project = import.project_id;
        let guard = Arc::new(ImportGuardBridge {
            inner: import.authorization,
        });
        let key = import.idempotency_key;
        let mut request = ImportRequest {
            tenant_id: p.tenant_id.clone(),
            project_id: project.to_owned(),
            datasource: String::new(),
            principal_id: p.id.clone(),
            base_version: import.base_version,
            base_checksum: import.base_checksum,
            idempotency_key: key.clone(),
            authorize: guard.clone(),
            request_identity: json!({"kind":"external_load_v1","entities":entities}),
            create_schema: None,
            retyped: Vec::new(),
            preparation: None,
            finalizer: None,
            scheduled: false,
        };
        let digest = request.request_sha256()?;
        let replay = async || {
            dataviz_service_sources::AuthorizeGuard::authorize(guard.as_ref()).await?;
            self.store
                .external_load_replay(&p.tenant_id, &p.id, project, &key, &digest)
                .await
        };
        if let Some(result) = replay().await? {
            return Ok(result);
        }
        let started = Instant::now();
        let mut sources = self.ready(p, project).await?;
        let mut limits = self.limits;
        let mut tables = Vec::with_capacity(entities.len());
        let mut rows = BTreeMap::new();
        let mut skipped = BTreeMap::new();
        for entity in &entities {
            let source = sources.remove(entity).ok_or_else(|| unknown(entity))?;
            let credentials = self
                .credentials(p, project, &source.server)
                .await
                .map_err(|problem| concerning(entity, problem))?;
            let endpoint = self
                .network
                .endpoint(&source.server)
                .await
                .map_err(|problem| concerning(entity, problem))?;
            limits.max_time = self.limits.max_time.saturating_sub(started.elapsed());
            if limits.max_time.is_zero() {
                return fail(
                    413,
                    "TABULAR_BUDGET_EXCEEDED",
                    "The load took too long. Load fewer tables at a time.",
                );
            }
            let loaded = load_external_source(
                entity,
                &source,
                &endpoint,
                &Login {
                    username: &credentials.username,
                    password: &credentials.password,
                },
                &limits,
                guard.as_ref(),
            )
            .await
            .map_err(|problem| concerning(entity, problem))?;
            let bytes: usize = loaded
                .table
                .batches
                .iter()
                .map(|batch| batch.get_array_memory_size())
                .sum();
            limits.max_bytes = limits.max_bytes.saturating_sub(bytes);
            rows.insert(entity.clone(), loaded.table.row_count);
            if !loaded.skipped.is_empty() {
                skipped.insert(entity.clone(), loaded.skipped);
            }
            tables.push(loaded.table);
        }
        request.finalizer = Some(Arc::new(LoadedMarker {
            tenant: p.tenant_id.clone(),
            project: project.to_owned(),
            principal: p.id.clone(),
            entities,
            key: key.clone(),
            rows: json!(rows),
            skipped: json!(skipped),
        }));
        let result = self.managed.bind_sources(request, tables).await?;
        if result.replayed {
            return replay()
                .await?
                .ok_or_else(|| ServiceError::internal("Missing external load mutation."));
        }
        let mut result = serde_json::to_value(result).map_err(ServiceError::internal)?;
        result["rows"] = json!(rows);
        result["skipped_columns"] = json!(skipped);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dataviz_service_core::external_source::SourceConnector;

    struct Fixed(&'static str);

    #[async_trait]
    impl DnsResolver for Fixed {
        async fn resolve(&self, _: &str, port: u16) -> Result<Vec<SocketAddr>, std::io::Error> {
            Ok(self
                .0
                .split(',')
                .filter_map(|address| address.parse().ok())
                .map(|address: IpAddr| SocketAddr::new(address, port))
                .collect())
        }
    }

    fn server(host: &str) -> SourceServer {
        SourceServer {
            connector: SourceConnector::Postgres,
            host: host.into(),
            port: 5432,
            database: "shop".into(),
            username: String::new(),
        }
    }

    #[test]
    fn a_failed_load_names_its_table_and_nothing_else() {
        let refused = ServiceError::new("db.internal said no", 422, "EXTERNAL_SOURCE_CHANGED");
        let named = concerning("Sales", refused);
        assert_eq!(
            (named.status, named.code.as_str()),
            (422, "EXTERNAL_SOURCE_CHANGED")
        );
        assert_eq!(named.message, "Sales");
        assert!(named.correlation_id.is_empty());
        let denied = concerning("Sales", ServiceError::access_denied());
        assert!(!denied.message.contains("Sales"));
        assert!(!denied.correlation_id.is_empty());
    }

    #[tokio::test]
    async fn private_addresses_need_an_operator_decision() {
        let network = |private, plaintext, addresses| {
            SourceNetwork::new(private, plaintext, Arc::new(Fixed(addresses)))
        };
        let public = network("", "", "8.8.8.8");
        assert!(public.endpoint(&server("db.test")).await.unwrap().encrypted);
        for addresses in ["10.0.0.4", "8.8.8.8,127.0.0.1", "169.254.169.254", "::1"] {
            let refused = network("other.test", "db.test", addresses)
                .endpoint(&server("db.test"))
                .await
                .unwrap_err();
            assert_eq!(refused.code, "EXTERNAL_SOURCE_PRIVATE_ADDRESS");
        }
        let literal = public.endpoint(&server("127.0.0.1")).await.unwrap_err();
        assert_eq!(literal.code, "EXTERNAL_SOURCE_PRIVATE_ADDRESS");
        let missing = network("", "", "").endpoint(&server("db.test")).await;
        assert_eq!(missing.unwrap_err().code, "EXTERNAL_SOURCE_UNREACHABLE");
        let allowed = network("DB.test, x", "", "10.0.0.4");
        assert!(
            allowed
                .endpoint(&server("db.test"))
                .await
                .unwrap()
                .encrypted
        );
        let plain = network("db.test", "db.test", "10.0.0.4");
        assert!(!plain.endpoint(&server("db.test")).await.unwrap().encrypted);
        let public_plain = network("", "db.test", "8.8.8.8");
        assert!(
            public_plain
                .endpoint(&server("db.test"))
                .await
                .unwrap()
                .encrypted
        );
    }

    #[tokio::test]
    async fn addresses_outside_public_unicast_are_refused() {
        for address in [
            "224.0.0.1",
            "192.0.0.9",
            "ff02::1",
            "::ffff:8.8.8.8",
            "::ffff:224.0.0.1",
            "64:ff9b::1",
        ] {
            let network = SourceNetwork::new("", "", Arc::new(Fixed(address)));
            for host in ["db.test", address] {
                let refused = network.endpoint(&server(host)).await.unwrap_err();
                assert_eq!(refused.code, "EXTERNAL_SOURCE_PRIVATE_ADDRESS", "{address}");
            }
        }
        let allowed = SourceNetwork::new("db.test", "", Arc::new(Fixed("224.0.0.1")));
        assert!(allowed.endpoint(&server("db.test")).await.is_ok());
    }

    #[test]
    fn a_password_is_bound_to_its_project_and_server() {
        let scope = secret_scope("p", "postgres://a:1/b");
        assert_ne!(scope, secret_scope("q", "postgres://a:1/b"));
        assert_ne!(scope, secret_scope("p", "postgres://a:1/c"));
        assert!(scope.chars().count() <= 200);
    }
}
