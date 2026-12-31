use std::ops::Deref;
use std::sync::Arc;

use dataviz_pycompat::parse_float;
use dataviz_semantic_authoring::value::py_str;
use dataviz_service_core::write_receipt::{UnresolvedWrite, VerifiedWriteOutcome, WriteReceipt};
use dataviz_service_core::{Database, ServiceResult, SharedObjects, TenantTransaction};
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, Row, Transaction};

use crate::authoring_read::IrDocuments;
use crate::runtime_rows::{RuntimePage, VersionContent};
use crate::snapshots::{DatasetSnapshotStorage, RuntimeResults, TenantCache};
use crate::version_cache::VersionCache;

pub const DEFAULT_MAX_QUERY_ROWS: i64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LifecycleSettings {
    pub enabled: bool,
    pub lease_seconds: f64,
    pub gc_grace_seconds: f64,
}

impl Default for LifecycleSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            lease_seconds: 300.0,
            gc_grace_seconds: 3600.0,
        }
    }
}

fn lifecycle_seconds(name: &str, raw: Option<String>) -> Result<Option<f64>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    parse_float(&raw)
        .filter(|seconds| seconds.is_finite() && *seconds >= 1.0)
        .map(Some)
        .ok_or_else(|| format!("{name} must be finite and >= 1"))
}

impl LifecycleSettings {
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let defaults = Self::default();
        let seconds = |name: &str| lifecycle_seconds(name, lookup(name));
        Ok(Self {
            enabled: seconds("DATAVIZ_MAINTENANCE_GC_SECONDS")?.is_some(),
            lease_seconds: seconds("DATAVIZ_SNAPSHOT_LEASE_SECONDS")?
                .unwrap_or(defaults.lease_seconds),
            gc_grace_seconds: seconds("DATAVIZ_SNAPSHOT_GC_GRACE_SECONDS")?
                .unwrap_or(defaults.gc_grace_seconds),
        })
    }
}

pub struct StoreOptions {
    pub max_connections: usize,
    pub max_query_rows: i64,
    pub require_restricted_runtime_login: bool,
    pub lifecycle: LifecycleSettings,
    pub image_storage: Option<SharedObjects>,
    pub snapshot_storage: Option<Arc<dyn DatasetSnapshotStorage>>,
    pub tenant_cache: Option<Arc<dyn TenantCache>>,
    pub runtime_results: Option<Arc<dyn RuntimeResults>>,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            max_connections: 10,
            max_query_rows: DEFAULT_MAX_QUERY_ROWS,
            require_restricted_runtime_login: false,
            lifecycle: LifecycleSettings::default(),
            image_storage: None,
            snapshot_storage: None,
            tenant_cache: None,
            runtime_results: None,
        }
    }
}

impl StoreOptions {
    fn validate(&self) -> Result<(), String> {
        if self.max_connections < 1 {
            return Err("Invalid PostgreSQL pool bounds".into());
        }
        if self.max_query_rows < 1 {
            return Err("max_query_rows must be positive".into());
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct PostgresStore {
    pub(crate) database: Database,
    pub(crate) max_query_rows: i64,
    pub(crate) lifecycle: LifecycleSettings,
    pub(crate) image_storage: Option<SharedObjects>,
    pub(crate) snapshot_storage: Option<Arc<dyn DatasetSnapshotStorage>>,
    pub(crate) tenant_cache: Option<Arc<dyn TenantCache>>,
    pub(crate) runtime_results: Option<Arc<dyn RuntimeResults>>,
    pub(crate) documents: Arc<VersionCache<IrDocuments>>,
    pub(crate) runtime_pages: Arc<VersionCache<RuntimePage>>,
    pub(crate) runtime_content: Arc<VersionCache<VersionContent>>,
}

pub enum StoreTransaction<'a> {
    Pooled(TenantTransaction),
    Leased(Transaction<'a>),
}

impl StoreTransaction<'_> {
    pub async fn query_opt(
        &self,
        statement: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, tokio_postgres::Error> {
        match self {
            Self::Pooled(transaction) => transaction.query_opt(statement, params).await,
            Self::Leased(transaction) => transaction.query_opt(statement, params).await,
        }
    }

    pub async fn commit(self) -> ServiceResult<()> {
        match self {
            Self::Pooled(transaction) => transaction.commit().await,
            Self::Leased(transaction) => Ok(transaction.commit().await?),
        }
    }
}

impl Deref for StoreTransaction<'_> {
    type Target = Client;

    fn deref(&self) -> &Client {
        match self {
            Self::Pooled(transaction) => transaction,
            Self::Leased(transaction) => transaction.client(),
        }
    }
}

const RESTRICTED_LOGIN_SQL: &str =
    "SELECT r.rolname::text, r.rolcanlogin, r.rolsuper, r.rolbypassrls,
                              r.rolcreaterole, r.rolcreatedb, r.rolreplication,
                              has_schema_privilege(r.rolname, 'public', 'CREATE'),
                              has_database_privilege(r.rolname, current_database(), 'CREATE'),
                              EXISTS (
                                  SELECT 1 FROM pg_namespace n
                                  WHERE n.nspname='public' AND n.nspowner=r.oid
                              ),
                              EXISTS (
                                  SELECT 1
                                  FROM pg_class c
                                  JOIN pg_namespace n ON n.oid=c.relnamespace
                                  WHERE n.nspname='public'
                                    AND c.relkind IN ('r','p','v','m','S','f')
                                    AND c.relowner=r.oid
                              ),
                              EXISTS (
                                  SELECT 1 FROM pg_roles inherited
                                  WHERE inherited.oid <> r.oid
                                    AND (inherited.rolsuper
                                         OR inherited.rolbypassrls
                                         OR inherited.rolcreaterole
                                         OR inherited.rolcreatedb
                                         OR inherited.rolreplication)
                                    AND pg_has_role(r.rolname, inherited.oid, 'MEMBER')
                              )
                       FROM pg_roles r
                       WHERE r.rolname = session_user";

const LOGIN_UNVERIFIED: &str = "PostgreSQL runtime login could not be verified";

impl PostgresStore {
    pub async fn check_write(&self, receipt: &WriteReceipt) -> ServiceResult<()> {
        let tx = self.transaction(&receipt.tenant).await?;
        let result = receipt.check(&tx).await;
        tx.commit().await?;
        result
    }

    pub async fn reserve_write(&self, receipt: &WriteReceipt) -> ServiceResult<i64> {
        let tx = self.transaction(&receipt.tenant).await?;
        let result = receipt.reserve(&tx).await;
        tx.commit().await?;
        result
    }

    pub async fn finish_write(
        &self,
        receipt: &WriteReceipt,
        attempt: i64,
        completed: bool,
    ) -> ServiceResult<()> {
        let state = if completed { "completed" } else { "uncertain" };
        self.transition_write(receipt, attempt, "pending", state)
            .await
    }

    pub async fn reconcile_write(
        &self,
        receipt: &WriteReceipt,
        attempt: i64,
        observed: UnresolvedWrite,
        verified: VerifiedWriteOutcome,
    ) -> ServiceResult<()> {
        let expected = match observed {
            UnresolvedWrite::Pending => "pending",
            UnresolvedWrite::Uncertain => "uncertain",
        };
        let state = match verified {
            VerifiedWriteOutcome::Applied => "completed",
            VerifiedWriteOutcome::NoEffectAfterQuiescence => "retryable",
        };
        self.transition_write(receipt, attempt, expected, state)
            .await?;
        tracing::info!(tenant = ?receipt.tenant, principal = ?receipt.principal, operation = ?receipt.operation, key_digest = ?receipt.key_digest, attempt, ?observed, ?verified, "write_reconciled");
        Ok(())
    }

    async fn transition_write(
        &self,
        receipt: &WriteReceipt,
        attempt: i64,
        expected: &str,
        state: &str,
    ) -> ServiceResult<()> {
        let tx = self.transaction(&receipt.tenant).await?;
        let changed = tx
            .execute(
                "UPDATE write_receipts SET state=$6,updated_at=now()
             WHERE tenant_id=$1 AND principal_id=$2 AND operation=$3 AND key_digest=$4
             AND attempt=$5 AND state=$7",
                &[
                    &receipt.tenant,
                    &receipt.principal,
                    &receipt.operation,
                    &receipt.key_digest,
                    &attempt,
                    &state,
                    &expected,
                ],
            )
            .await?;
        tx.commit().await?;
        if changed != 1 {
            return Err(WriteReceipt::uncertain());
        }
        Ok(())
    }

    pub async fn new(dsn: &str, options: StoreOptions) -> Result<Self, String> {
        if dsn.trim().is_empty() {
            return Err("PostgreSQL DSN is required".into());
        }
        options.validate()?;
        let database = Database::new(dsn, options.max_connections)?;
        Self::from_database(database, options).await
    }

    pub async fn from_database(database: Database, options: StoreOptions) -> Result<Self, String> {
        options.validate()?;
        let store = Self {
            database,
            max_query_rows: options.max_query_rows,
            lifecycle: options.lifecycle,
            image_storage: options.image_storage,
            snapshot_storage: options.snapshot_storage,
            tenant_cache: options.tenant_cache,
            runtime_results: options.runtime_results,
            documents: Arc::default(),
            runtime_pages: Arc::default(),
            runtime_content: Arc::default(),
        };
        if options.require_restricted_runtime_login
            && let Err(error) = store.assert_restricted_runtime_login().await
        {
            store.database.close();
            return Err(error);
        }
        Ok(store)
    }

    async fn assert_restricted_runtime_login(&self) -> Result<(), String> {
        let connection = self
            .database
            .connection()
            .await
            .map_err(|error| error.message)?;
        let row = connection
            .query_opt(RESTRICTED_LOGIN_SQL, &[])
            .await
            .map_err(|_| LOGIN_UNVERIFIED)?
            .ok_or("PostgreSQL session_user is not a known login role")?;
        let name: String = row.try_get(0).map_err(|_| LOGIN_UNVERIFIED)?;
        let can_login: bool = row.try_get(1).map_err(|_| LOGIN_UNVERIFIED)?;
        let mut privileged = !can_login;
        for index in 2..12usize {
            let flag: bool = row.try_get(index).map_err(|_| LOGIN_UNVERIFIED)?;
            privileged |= flag;
        }
        if privileged {
            return Err(format!(
                "PostgreSQL role {} is not a restricted runtime login; \
                 requires LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEROLE NOCREATEDB \
                 NOREPLICATION, no privileged memberships/ownership, and no effective \
                 CREATE privilege. Use a separate admin DSN for migrations.",
                py_str(&name)
            ));
        }
        Ok(())
    }

    pub fn database(&self) -> &Database {
        &self.database
    }

    pub fn max_query_rows(&self) -> i64 {
        self.max_query_rows
    }

    pub async fn close(&self) {
        if let Some(cache) = &self.tenant_cache {
            cache.close().await;
        }
        self.database.close();
    }

    pub async fn transaction(&self, tenant_id: &str) -> ServiceResult<TenantTransaction> {
        self.database.transaction(tenant_id).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(entries: &[(&str, &str)]) -> Result<LifecycleSettings, String> {
        LifecycleSettings::from_lookup(|name| {
            entries
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn lifecycle_settings_follow_the_environment_contract() {
        assert_eq!(settings(&[]).unwrap(), LifecycleSettings::default());
        let enabled = settings(&[
            ("DATAVIZ_MAINTENANCE_GC_SECONDS", "60"),
            ("DATAVIZ_SNAPSHOT_LEASE_SECONDS", "1.5"),
        ])
        .unwrap();
        assert!(enabled.enabled);
        assert_eq!(enabled.lease_seconds, 1.5);
        for invalid in ["0", "0.99", "nan", "inf", "-5", "soon"] {
            assert_eq!(
                settings(&[("DATAVIZ_SNAPSHOT_GC_GRACE_SECONDS", invalid)]).unwrap_err(),
                "DATAVIZ_SNAPSHOT_GC_GRACE_SECONDS must be finite and >= 1"
            );
        }
    }

    #[test]
    fn construction_rejects_invalid_bounds() {
        let bounds = |max_connections, max_query_rows| {
            StoreOptions {
                max_connections,
                max_query_rows,
                ..StoreOptions::default()
            }
            .validate()
        };
        let pool = Err("Invalid PostgreSQL pool bounds".to_owned());
        assert_eq!(bounds(0, 1), pool);
        assert_eq!(
            bounds(1, 0),
            Err("max_query_rows must be positive".to_owned())
        );
        assert_eq!(bounds(1, 1), Ok(()));
    }
}
