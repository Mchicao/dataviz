use std::net::IpAddr;
use std::ops::Deref;
use std::time::Duration;

use deadpool_postgres::{
    Manager, ManagerConfig, Object, Pool, PoolError, RecyclingMethod, Runtime, Timeouts,
};
use tokio_postgres::config::{Host, SslMode};
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, Config, Row};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::error::{ServiceError, ServiceResult};

const POOL_WAIT: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const VERIFY_FULL: &str = "verify-full";
const INVALID_DSN: &str = "PostgreSQL DSN is invalid. Use postgresql://HOST:PORT/DATABASE with its user and password, and add ?sslmode=verify-full when the host is outside the internal network";
const EXTERNAL_DSN: &str = "PostgreSQL DSN names a host outside the internal network. Add ?sslmode=verify-full to the URL, or sslmode=verify-full to a key=value DSN";
const UNNAMED_ADDRESS: &str = "PostgreSQL DSN must name one host for each hostaddr. Add host, or use it instead of hostaddr, and add sslmode=verify-full when the host is outside the internal network";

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

pub fn check_dsn(dsn: &str) -> Result<(), String> {
    parse_dsn(dsn).map(|_| ())
}

fn parse_dsn(dsn: &str) -> Result<Config, String> {
    if dsn.trim().is_empty() {
        return Err("PostgreSQL DSN is required".into());
    }
    let (mut config, verified) = match dsn.parse::<Config>() {
        Ok(config) => (config, false),
        Err(_) => (verified_config(dsn).ok_or(INVALID_DSN)?, true),
    };
    let hosts = config.get_hosts();
    let addresses = config.get_hostaddrs();
    if hosts.is_empty() && addresses.is_empty() {
        return Err(INVALID_DSN.into());
    }
    if !addresses.is_empty() && addresses.len() != hosts.len() {
        return Err(UNNAMED_ADDRESS.into());
    }
    if !verified
        && !(hosts.iter().all(is_internal_host)
            && addresses.iter().copied().all(is_internal_address))
    {
        return Err(EXTERNAL_DSN.into());
    }
    config.connect_timeout(CONNECT_TIMEOUT);
    Ok(config)
}

fn verified_config(dsn: &str) -> Option<Config> {
    dsn.match_indices(VERIFY_FULL).find_map(|(start, _)| {
        let end = start + VERIFY_FULL.len();
        let with_mode = |mode: &str| {
            [&dsn[..start], mode, &dsn[end..]]
                .concat()
                .parse::<Config>()
                .ok()
        };
        let encrypted = with_mode("require")?;
        let plain = with_mode("disable")?;
        (encrypted.get_ssl_mode() == SslMode::Require && plain.get_ssl_mode() == SslMode::Disable)
            .then_some(encrypted)
    })
}

fn is_internal_host(host: &Host) -> bool {
    match host {
        #[cfg(unix)]
        Host::Unix(_) => true,
        Host::Tcp(name) => match name.parse::<IpAddr>() {
            Ok(address) => is_internal_address(address),
            Err(_) => {
                name.starts_with(|first: char| first.is_ascii_alphabetic())
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            }
        },
    }
}

fn is_internal_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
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
    fn internal_hosts_keep_the_requested_transport() {
        for (dsn, expected) in [
            ("postgresql://u@postgres:5432/dataviz", SslMode::Prefer),
            ("postgresql://u@db:5432/dataviz", SslMode::Prefer),
            (
                "postgres://u@LOCALHOST,db-2,127.2.3.4/app?sslmode=disable",
                SslMode::Disable,
            ),
            (
                "host=10.0.0.1,172.16.0.1,172.31.255.255,192.168.9.8 sslmode=require",
                SslMode::Require,
            ),
            ("host=db,db-2 hostaddr=127.0.0.1,10.1.1.1", SslMode::Prefer),
            (
                "postgres://u@[::1],[FC00::1],[fdff::2],[fe80::1],[febf::1]/app",
                SslMode::Prefer,
            ),
            (
                "postgres://u@%64b/app?hostaddr=192.168.1.1",
                SslMode::Prefer,
            ),
            (
                "postgres://u:sslmode=verify-ca@db/app?application_name=sslmode=verify-full",
                SslMode::Prefer,
            ),
            (
                "host=db password='quoted \\' sslmode=verify-full' sslmode='disable'",
                SslMode::Disable,
            ),
            ("host=db password=a/b?c#d", SslMode::Prefer),
        ] {
            assert_eq!(parse_dsn(dsn).unwrap().get_ssl_mode(), expected, "{dsn}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_sockets_are_internal() {
        for dsn in [
            "host=/var/run/postgresql",
            "postgres://u@%2Ftmp/app",
            "postgres:///app?host=%2Ftmp",
        ] {
            assert!(parse_dsn(dsn).is_ok(), "{dsn}");
        }
        assert!(parse_dsn("host=/tmp,db.example").is_err());
    }

    #[test]
    fn verified_connections_require_encryption_and_keep_the_password() {
        for dsn in [
            "postgresql://u:sslmode=verify-full@db.example/app?sslmode=verify-full",
            "postgres://u:sslmode=verify-full@db,db.example/app?sslmode=verify-full&connect_timeout=3",
            "postgres://u:sslmode=verify-full@db.example/app?hostaddr=203.0.113.5&%73slmode=verify-full",
            "host = db.example password='sslmode=verify-full' sslmode = 'verify-full'",
            "sslmode=verify-full host=203.0.113.5 password=sslmode=verify-full",
        ] {
            let config = parse_dsn(dsn).unwrap();
            assert_eq!(config.get_ssl_mode(), SslMode::Require, "{dsn}");
            assert_eq!(
                config.get_password(),
                Some(b"sslmode=verify-full".as_slice()),
                "{dsn}"
            );
        }
    }

    #[test]
    fn refused_dsns_explain_the_fix_without_disclosing_secrets() {
        for dsn in [
            "postgres://hidden:sensitive@db.example/app",
            "postgres://hidden:sensitive@db.example:bad/app",
            "postgres://hidden:sslmode=verify-full@db.example/app",
            "postgres://u@db.example/app?password=sslmode=verify-full",
            "postgres://u@db.example/app?application_name=sslmode%3Dverify-full",
            "postgres://u@db.example/app?channel_binding=verify-full",
            "postgres://u@db.example/app?sslmode=require&channel_binding=verify-full",
            "postgres://u@db%2Eexample/app?sslmode=prefer",
            "postgres://u@db,db.example/app?sslmode=disable",
            "postgres://u@db.example,localhost/app?sslmode=require",
            "postgres://u@db/app?%68ost=remote.example",
            "postgres://u@db/app?hostaddr=10.0.0.1%2C203.0.113.1",
            "postgres://db/app?application_name=a@remote.example",
            "postgres://u@[2001:db8::1]/app",
            "postgres://u@db.example/app?sslmode=verify-ca",
            "postgres://u@db.example/app?sslmode=verify-full&%73slmode=disable",
            "postgres://u@db.example/app?sslmode=prefer&SSLMODE=verify-full",
            "host=remote.example host=db user=hidden password='sensitive sslmode=verify-full'",
            "host=db hostaddr=203.0.113.1",
            "hostaddr=2001:db8::1",
            "host=172.15.255.255",
            "host=172.32.0.1",
            "host=169.254.1.1",
            "host=192.169.0.1",
            "host=fec0::1",
            "host=::ffff:203.0.113.1",
            "host=3405803777",
            "host=0xcb007101",
            "host=db.example sslmode=verify-full sslmode=disable",
            "host=db.example sslmode=verify-full'",
            "host=db.example password=escaped\\ sslmode=verify-full",
            "host=db.example password='sensitive \\' sslmode=verify-full'",
            "user=hidden password=sensitive",
        ] {
            let error = check_dsn(dsn).unwrap_err();
            assert!(error.contains("sslmode=verify-full"), "{dsn}");
            assert!(
                !error.contains("hidden") && !error.contains("sensitive") && !error.contains(dsn),
                "{dsn}"
            );
        }
        assert!(check_dsn("  ").is_err());
    }

    #[test]
    fn addresses_need_a_host_name_for_encrypted_connections() {
        for dsn in [
            "hostaddr=127.0.0.1",
            "hostaddr=10.1.1.1 sslmode=disable",
            "hostaddr=203.0.113.5 sslmode=verify-full",
            "postgres:///app?hostaddr=10.1.1.1",
            "host=db hostaddr=10.1.1.1,10.1.1.2",
            "host=db,db-2 hostaddr=10.1.1.1",
        ] {
            assert_eq!(check_dsn(dsn).unwrap_err(), UNNAMED_ADDRESS, "{dsn}");
        }
        assert!(check_dsn("host=db.example hostaddr=203.0.113.5 sslmode=verify-full").is_ok());
    }
}
