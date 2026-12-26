use std::ops::Deref;
use std::str::FromStr;
use std::time::Duration;

use deadpool_postgres::{
    Manager, ManagerConfig, Object, Pool, PoolError, RecyclingMethod, Runtime, Timeouts,
};
use tokio_postgres::config::SslMode;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, Config, Row};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::error::{ServiceError, ServiceResult};

const POOL_WAIT: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Database {
    pool: Pool,
    config: Config,
    tls: MakeRustlsConnect,
}

impl Database {
    pub fn new(dsn: &str, max_connections: usize) -> Result<Self, String> {
        if max_connections == 0 {
            return Err("Invalid PostgreSQL pool bounds".into());
        }
        let config = parse_dsn(dsn)?;
        let tls = tls_connector()?;
        let manager = Manager::from_config(
            config.clone(),
            tls.clone(),
            ManagerConfig {
                recycling_method: RecyclingMethod::Verified,
            },
        );
        let pool = Pool::builder(manager)
            .max_size(max_connections)
            .runtime(Runtime::Tokio1)
            .timeouts(Timeouts {
                wait: Some(POOL_WAIT),
                create: Some(CONNECT_TIMEOUT),
                recycle: Some(CONNECT_TIMEOUT),
            })
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self { pool, config, tls })
    }

    pub async fn connection(&self) -> ServiceResult<Object> {
        self.pool.get().await.map_err(|error| match error {
            PoolError::Timeout(_) => ServiceError::database_busy(),
            PoolError::Backend(error) => error.into(),
            other => ServiceError::internal(other),
        })
    }

    pub async fn dedicated(&self) -> ServiceResult<Client> {
        let (client, connection) =
            tokio::time::timeout(CONNECT_TIMEOUT, self.config.connect(self.tls.clone()))
                .await
                .map_err(|_| ServiceError::database_busy())??;
        tokio::spawn(async move {
            if connection.await.is_err() {
                tracing::warn!("dedicated_postgres_connection_closed");
            }
        });
        Ok(client)
    }

    pub async fn transaction(&self, tenant_id: &str) -> ServiceResult<TenantTransaction> {
        let transaction = self.unopened().await?;
        let client = transaction.held();
        let adopt = client.prepare_cached(ADOPT_TENANT).await?;
        let tenant = [&tenant_id as &(dyn ToSql + Sync)];
        tokio::try_join!(
            biased;
            client.batch_execute("BEGIN"),
            client.execute(&adopt, &tenant),
        )?;
        Ok(transaction)
    }

    pub async fn tenant_rows(
        &self,
        tenant_id: &str,
        statement: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> ServiceResult<Vec<Row>> {
        let mut transaction = self.unopened().await?;
        let client = transaction.held();
        let adopt = client.prepare_cached(ADOPT_TENANT).await?;
        let tenant = [&tenant_id as &(dyn ToSql + Sync)];
        let statement = client.prepare_cached(statement).await?;
        let ((), _, rows, ()) = tokio::try_join!(
            biased;
            client.batch_execute("BEGIN"),
            client.execute(&adopt, &tenant),
            client.query(&statement, params),
            client.batch_execute("COMMIT"),
        )?;
        drop(transaction.client.take());
        Ok(rows)
    }

    pub async fn tenant_row(
        &self,
        tenant_id: &str,
        statement: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> ServiceResult<Option<Row>> {
        let rows = self.tenant_rows(tenant_id, statement, params).await?;
        Ok(rows.into_iter().next())
    }

    async fn unopened(&self) -> ServiceResult<TenantTransaction> {
        Ok(TenantTransaction {
            client: Some(self.connection().await?),
        })
    }

    pub fn listener_config(&self) -> (Config, MakeRustlsConnect) {
        (self.config.clone(), self.tls.clone())
    }

    pub fn close(&self) {
        self.pool.close();
    }
}

const ADOPT_TENANT: &str = "SELECT set_config('app.tenant_id', $1, true)";

pub struct TenantTransaction {
    client: Option<Object>,
}

impl TenantTransaction {
    fn held(&self) -> &Object {
        self.client
            .as_ref()
            .expect("transaction client is present until commit or rollback")
    }

    pub async fn query(
        &self,
        statement: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, tokio_postgres::Error> {
        let client = self.held();
        let statement = client.prepare_cached(statement).await?;
        client.query(&statement, params).await
    }

    pub async fn query_opt(
        &self,
        statement: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, tokio_postgres::Error> {
        let client = self.held();
        let statement = client.prepare_cached(statement).await?;
        client.query_opt(&statement, params).await
    }

    pub async fn query_one(
        &self,
        statement: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, tokio_postgres::Error> {
        let client = self.held();
        let statement = client.prepare_cached(statement).await?;
        client.query_one(&statement, params).await
    }

    pub async fn execute(
        &self,
        statement: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, tokio_postgres::Error> {
        let client = self.held();
        let statement = client.prepare_cached(statement).await?;
        client.execute(&statement, params).await
    }

    pub async fn commit(mut self) -> ServiceResult<()> {
        self.batch_execute("COMMIT").await?;
        drop(self.client.take());
        Ok(())
    }

    pub async fn rollback(mut self) -> ServiceResult<()> {
        self.batch_execute("ROLLBACK").await?;
        drop(self.client.take());
        Ok(())
    }
}

impl Deref for TenantTransaction {
    type Target = Client;

    fn deref(&self) -> &Client {
        self.held()
    }
}

impl Drop for TenantTransaction {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            drop(Object::take(client));
        }
    }
}

fn parse_dsn(dsn: &str) -> Result<Config, String> {
    if dsn.trim().is_empty() {
        return Err("PostgreSQL DSN is required".into());
    }
    let verified = dsn.contains("sslmode=verify-full");
    if dsn.contains("sslmode=verify-ca") {
        return Err("PostgreSQL DSN must use sslmode=verify-full".into());
    }
    let supported = dsn.replace("sslmode=verify-full", "sslmode=require");
    let mut config = Config::from_str(&supported).map_err(|_| "PostgreSQL DSN is invalid")?;
    if verified {
        config.ssl_mode(SslMode::Require);
    }
    config.connect_timeout(CONNECT_TIMEOUT);
    Ok(config)
}

fn tls_connector() -> Result<MakeRustlsConnect, String> {
    let provider = rustls::crypto::ring::default_provider();
    let native = rustls_native_certs::load_native_certs();
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(native.certs);
    let config = rustls::ClientConfig::builder_with_provider(provider.into())
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(MakeRustlsConnect::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_tls_is_required_and_weaker_verification_is_rejected() {
        let config = parse_dsn("postgresql://u:p@db.example/app?sslmode=verify-full").unwrap();
        assert_eq!(config.get_ssl_mode(), SslMode::Require);
        assert!(parse_dsn("postgresql://u:p@db.example/app?sslmode=verify-ca").is_err());
        assert!(parse_dsn("  ").is_err());
    }

    #[test]
    fn invalid_dsn_errors_never_echo_the_connection_string() {
        let error = parse_dsn("postgresql://user:hunter2@host:notaport/db").unwrap_err();
        assert!(!error.contains("hunter2"));
    }
}
