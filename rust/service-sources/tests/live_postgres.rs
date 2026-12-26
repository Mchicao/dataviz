use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use arrow_array::array::{
    Array, Date32Array, Decimal128Array, Int64Array, StringArray, TimestampMicrosecondArray,
};
use async_trait::async_trait;
use dataviz_service_core::{Database, ServiceError, ServiceResult};
use dataviz_service_sources::{
    AlwaysAuthorized, AuthorizeGuard, CredentialRef, EXTRACT_BATCH_SIZE, NeverCancelled,
    PgTabularRefreshRepository, PhysicalField, PhysicalType, PostgresConfig,
    PostgresConnectionFactory, PostgresExtractSession, PostgresSourceDirectory,
    PostgresSourceProfile, SecretResolver, SyncAuthorizeGuard, TabularRefreshRepository,
    TimestampUnit, TokioPostgresSession, VerifiedTlsPostgresFactory, quote_column,
};
use dataviz_tabular_ingest::MAX_IMPORT_BYTES;
use tokio_postgres::config::Host;
use tokio_postgres::{Client, Config, NoTls};
use uuid::Uuid;

struct EnvSecret(String);

#[async_trait]
impl SecretResolver for EnvSecret {
    async fn resolve(&self, _credential_ref: &CredentialRef) -> ServiceResult<String> {
        Ok(self.0.clone())
    }
}

struct LiveTestFactory {
    dsn: String,
    verified: Option<VerifiedTlsPostgresFactory>,
}

impl LiveTestFactory {
    fn new(dsn: &str) -> Self {
        let verified = if dsn.contains("sslmode=verify-full") {
            Some(VerifiedTlsPostgresFactory::new().expect("verified tls factory"))
        } else {
            None
        };
        Self {
            dsn: dsn.to_owned(),
            verified,
        }
    }
}

#[async_trait]
impl PostgresConnectionFactory for LiveTestFactory {
    async fn connect(
        &self,
        config: &PostgresConfig,
        password: &str,
    ) -> ServiceResult<Box<dyn PostgresExtractSession>> {
        if let Some(factory) = &self.verified {
            return factory.connect(config, password).await;
        }
        let pg_cfg =
            Config::from_str(&self.dsn).map_err(|_| ServiceError::bad_request("invalid dsn"))?;
        let (client, connection) = pg_cfg
            .connect(NoTls)
            .await
            .map_err(|_| ServiceError::new("connect failed", 502, "SOURCE_READ_ERROR"))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(Box::new(TokioPostgresSession::new(client)))
    }
}

async fn connect_admin(dsn: &str) -> Client {
    let supported = dsn.replace("sslmode=verify-full", "sslmode=require");
    let cfg = Config::from_str(&supported).expect("admin dsn");
    if dsn.contains("sslmode=verify-full") || dsn.contains("sslmode=require") {
        let native = rustls_native_certs::load_native_certs();
        let mut roots = rustls::RootCertStore::empty();
        roots.add_parsable_certificates(native.certs);
        let provider = rustls::crypto::ring::default_provider();
        let tls_cfg = rustls::ClientConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()
            .expect("tls protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tls = tokio_postgres_rustls::MakeRustlsConnect::new(tls_cfg);
        let (client, connection) = cfg.connect(tls).await.expect("admin tls connect");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        client
    } else {
        let (client, connection) = cfg.connect(NoTls).await.expect("admin connect");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        client
    }
}

fn config_from_dsn(dsn: &str) -> (PostgresConfig, String) {
    let supported = dsn.replace("sslmode=verify-full", "sslmode=require");
    let cfg = Config::from_str(&supported).expect("restricted dsn");
    let host = match cfg.get_hosts().first() {
        Some(Host::Tcp(name)) => name.clone(),
        _ => "127.0.0.1".into(),
    };
    let port = cfg.get_ports().first().copied().unwrap_or(5432);
    let database = cfg.get_dbname().unwrap_or("postgres").to_owned();
    let username = cfg.get_user().unwrap_or("postgres").to_owned();
    let password = cfg
        .get_password()
        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
        .unwrap_or_else(|| "unused".into());
    let pg_config = PostgresConfig::new(
        host,
        port,
        database,
        username,
        CredentialRef::new("test/live_extract").expect("credential ref"),
        10.0,
        "verify-full",
    )
    .expect("postgres config");
    (pg_config, password)
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn live_postgres_refresh_repository_smoke() {
    let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").expect("DATAVIZ_TEST_DATABASE_URL");
    let db = Database::new(&dsn, 2).expect("database pool");
    let repo = PgTabularRefreshRepository::new(db);
    let schedules = repo
        .list_schedules("tenant-smoke-nonexistent", None, 10)
        .await
        .expect("list schedules");
    assert!(schedules.is_empty());
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn live_postgres_extract_5000_rows_and_permission_denied() {
    let user_dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").expect("DATAVIZ_TEST_DATABASE_URL");
    let admin_dsn =
        std::env::var("DATAVIZ_TEST_ADMIN_DATABASE_URL").expect("DATAVIZ_TEST_ADMIN_DATABASE_URL");

    let (pg_config, password) = config_from_dsn(&user_dsn);
    let restricted_role = quote_column(&pg_config.username).expect("quoted role");
    let suffix = Uuid::new_v4().simple().to_string();
    let ok_table = format!("dv_extract_ok_{suffix}");
    let denied_table = format!("dv_extract_denied_{suffix}");
    let ok_ident = quote_column(&ok_table).expect("ok table ident");
    let denied_ident = quote_column(&denied_table).expect("denied table ident");

    let admin = connect_admin(&admin_dsn).await;
    let setup_result: Result<(), tokio_postgres::Error> = async {
        admin
            .batch_execute(&format!(
                "CREATE TABLE public.{ok_ident} ( \
                    id bigint NOT NULL, \
                    amount numeric(24,4), \
                    d date, \
                    ts timestamptz, \
                    label text \
                 ); \
                 INSERT INTO public.{ok_ident} (id, amount, d, ts, label) \
                 SELECT g, \
                        CASE WHEN g % 5 = 0 THEN NULL ELSE (g::numeric + 0.1234)::numeric(24,4) END, \
                        CASE WHEN g % 7 = 0 THEN NULL ELSE DATE '2026-01-01' + ((g % 365)::int) END, \
                        CASE WHEN g % 11 = 0 THEN NULL ELSE TIMESTAMPTZ '2026-01-01T00:00:00Z' + make_interval(secs => g) END, \
                        CASE WHEN g % 3 = 0 THEN NULL ELSE 'row-' || g::text END \
                 FROM generate_series(1, 5000) AS g; \
                 GRANT SELECT ON public.{ok_ident} TO {restricted_role}; \
                 CREATE TABLE public.{denied_ident} ( \
                    id bigint NOT NULL, \
                    amount numeric(24,4), \
                    d date, \
                    ts timestamptz, \
                    label text \
                 ); \
                 REVOKE ALL ON public.{denied_ident} FROM {restricted_role};"
            ))
            .await
    }
    .await;

    if let Err(err) = setup_result {
        let _ = admin
            .batch_execute(&format!(
                "DROP TABLE IF EXISTS public.{ok_ident}; DROP TABLE IF EXISTS public.{denied_ident};"
            ))
            .await;
        panic!("setup synthetic tables failed: {err}");
    }
    let user_dsn_owned = user_dsn.clone();
    let ok_table_owned = ok_table.clone();
    let denied_table_owned = denied_table.clone();
    let outcome = tokio::spawn(async move {
        let projection = vec![
            PhysicalField::new("id", PhysicalType::Int64, false),
            PhysicalField::decimal("amount", true, 24, 4),
            PhysicalField::new("d", PhysicalType::Date, true),
            PhysicalField::timestamp("ts", true, TimestampUnit::Us, Some("UTC".into())),
            PhysicalField::new("label", PhysicalType::String, true),
        ];
        let mut allowed = BTreeSet::new();
        allowed.insert("tester".to_owned());
        let ok_profile = PostgresSourceProfile {
            tenant_id: "tenant-live".into(),
            project_id: "project-live".into(),
            profile_id: "extract-ok".into(),
            label: "Live extract ok".into(),
            allowed_principals: allowed.clone(),
            config: pg_config.clone(),
            schema_name: "public".into(),
            table_name: ok_table_owned,
            projection: projection.clone(),
            max_rows: 10_000,
            max_bytes: MAX_IMPORT_BYTES,
            max_seconds: 10.0,
        };
        let denied_profile = PostgresSourceProfile {
            tenant_id: "tenant-live".into(),
            project_id: "project-live".into(),
            profile_id: "extract-denied".into(),
            label: "Live extract denied".into(),
            allowed_principals: allowed,
            config: pg_config,
            schema_name: "public".into(),
            table_name: denied_table_owned.clone(),
            projection: projection.clone(),
            max_rows: 10_000,
            max_bytes: MAX_IMPORT_BYTES,
            max_seconds: 10.0,
        };
        let factory = Arc::new(LiveTestFactory::new(&user_dsn_owned));
        let directory = PostgresSourceDirectory::new(
            vec![ok_profile.clone(), denied_profile.clone()],
            Arc::new(EnvSecret(password)),
            factory,
        )
        .expect("directory");

        let auth_calls = Arc::new(AtomicUsize::new(0));
        let auth_calls_clone = Arc::clone(&auth_calls);
        let auth: Arc<dyn AuthorizeGuard> = Arc::new(SyncAuthorizeGuard(move || {
            auth_calls_clone.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        let table = directory
            .read(
                &ok_profile,
                &projection,
                10_000,
                Arc::clone(&auth),
                Arc::new(NeverCancelled),
            )
            .await
            .expect("extract 5000 rows");
        assert_eq!(table.row_count, 5_000);
        assert!(table.batches.len() >= 5_000_usize.div_ceil(EXTRACT_BATCH_SIZE));
        assert!(auth_calls.load(Ordering::SeqCst) > 5_000 / EXTRACT_BATCH_SIZE);

        let mut seen_rows = 0usize;
        let mut null_amounts = 0usize;
        let mut null_dates = 0usize;
        let mut null_ts = 0usize;
        let mut null_labels = 0usize;
        for batch in &table.batches {
            let ids = batch
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .expect("id col");
            let amounts = batch
                .column(1)
                .as_any()
                .downcast_ref::<Decimal128Array>()
                .expect("amount col");
            let dates = batch
                .column(2)
                .as_any()
                .downcast_ref::<Date32Array>()
                .expect("date col");
            let timestamps = batch
                .column(3)
                .as_any()
                .downcast_ref::<TimestampMicrosecondArray>()
                .expect("ts col");
            let labels = batch
                .column(4)
                .as_any()
                .downcast_ref::<StringArray>()
                .expect("label col");
            for idx in 0..batch.num_rows() {
                let g = ids.value(idx);
                if g % 5 == 0 {
                    assert!(amounts.is_null(idx));
                    null_amounts += 1;
                } else {
                    assert_eq!(amounts.value(idx), i128::from(g) * 10_000 + 1_234);
                }
                if g % 7 == 0 {
                    assert!(dates.is_null(idx));
                    null_dates += 1;
                }
                if g % 11 == 0 {
                    assert!(timestamps.is_null(idx));
                    null_ts += 1;
                }
                if g % 3 == 0 {
                    assert!(labels.is_null(idx));
                    null_labels += 1;
                } else {
                    assert_eq!(labels.value(idx), format!("row-{g}"));
                }
                seen_rows += 1;
            }
        }
        assert_eq!(seen_rows, 5_000);
        assert_eq!(null_amounts, 1_000);
        assert_eq!(null_dates, 5_000 / 7);
        assert_eq!(null_ts, 5_000 / 11);
        assert_eq!(null_labels, 5_000 / 3);

        let denied_err = directory
            .read(
                &denied_profile,
                &projection,
                10_000,
                auth,
                Arc::new(NeverCancelled),
            )
            .await
            .expect_err("permission denied expected");
        assert!(!denied_err.message.contains(&denied_table_owned));
        assert!(!denied_err.message.contains(&user_dsn_owned));
    })
    .await;
    let _ = admin
        .batch_execute(&format!(
            "DROP TABLE IF EXISTS public.{ok_ident}; DROP TABLE IF EXISTS public.{denied_ident};"
        ))
        .await;
    outcome.expect("live postgres extract test panicked");
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn live_postgres_extract_reads_text_like_types() {
    let user_dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").expect("DATAVIZ_TEST_DATABASE_URL");
    let admin_dsn =
        std::env::var("DATAVIZ_TEST_ADMIN_DATABASE_URL").expect("DATAVIZ_TEST_ADMIN_DATABASE_URL");
    let (config, password) = config_from_dsn(&user_dsn);
    let role = quote_column(&config.username).expect("quoted role");
    let suffix = Uuid::new_v4().simple().to_string();
    let table_name = format!("dv_extract_types_{suffix}");
    let mood = format!("dv_extract_mood_{suffix}");
    let admin = connect_admin(&admin_dsn).await;
    let setup = admin
        .batch_execute(&format!(
            "CREATE EXTENSION IF NOT EXISTS citext; \
             CREATE TYPE public.{mood} AS ENUM ('calm', 'busy'); \
             CREATE TABLE public.{table_name} ( \
                key uuid, doc json, body jsonb, tags text[], counts integer[], \
                mood public.{mood}, email citext, code character(4), label varchar(8), note text \
             ); \
             INSERT INTO public.{table_name} VALUES \
                ('6f9619ff-8b86-d011-b42d-00c04fc964ff', '{{\"b\": 1,  \"a\": 2}}', \
                 '{{\"b\": 1,  \"a\": 2}}', ARRAY['x', 'y z', NULL], ARRAY[1, 2], 'busy', \
                 'MiXed@Example.test', 'ab', 'short', 'plain'), \
                (NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL); \
             GRANT SELECT ON public.{table_name} TO {role};"
        ))
        .await;
    let expected = [
        ("key", "6f9619ff-8b86-d011-b42d-00c04fc964ff"),
        ("doc", "{\"b\": 1,  \"a\": 2}"),
        ("body", "{\"a\": 2, \"b\": 1}"),
        ("tags", "{x,\"y z\",NULL}"),
        ("counts", "{1,2}"),
        ("mood", "busy"),
        ("email", "MiXed@Example.test"),
        ("code", "ab  "),
        ("label", "short"),
        ("note", "plain"),
    ];
    let projection: Vec<PhysicalField> = expected
        .iter()
        .map(|(name, _)| PhysicalField::new(*name, PhysicalType::String, true))
        .collect();
    let profile = PostgresSourceProfile {
        tenant_id: "tenant-live".into(),
        project_id: "project-live".into(),
        profile_id: "extract-types".into(),
        label: "Live extract types".into(),
        allowed_principals: BTreeSet::from(["tester".to_owned()]),
        config,
        schema_name: "public".into(),
        table_name: table_name.clone(),
        projection: projection.clone(),
        max_rows: 10,
        max_bytes: MAX_IMPORT_BYTES,
        max_seconds: 10.0,
    };
    let directory = PostgresSourceDirectory::new(
        vec![profile.clone()],
        Arc::new(EnvSecret(password)),
        Arc::new(LiveTestFactory::new(&user_dsn)),
    )
    .expect("directory");
    let outcome = directory
        .read(
            &profile,
            &projection,
            10,
            Arc::new(AlwaysAuthorized),
            Arc::new(NeverCancelled),
        )
        .await;
    let cleanup = admin
        .batch_execute(&format!(
            "DROP TABLE IF EXISTS public.{table_name}; DROP TYPE IF EXISTS public.{mood};"
        ))
        .await;
    setup.expect("setup typed table");
    cleanup.expect("remove typed table");
    let table = outcome.expect("extract text-like types");
    assert_eq!(table.row_count, 2);
    let batch = &table.batches[0];
    for (index, (name, value)) in expected.iter().enumerate() {
        let column = batch
            .column(index)
            .as_any()
            .downcast_ref::<StringArray>()
            .expect("text column");
        assert_eq!(column.value(0), *value, "{name}");
        assert!(column.is_null(1), "{name}");
    }
}
