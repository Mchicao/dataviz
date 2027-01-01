use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use dataviz_service_core::{ServiceError, ServiceResult};
use serde_json::Value;
use tokio_postgres::Client;

use crate::canonical::sha256_hex;
use crate::store::PostgresStore;

const MIGRATION_LOCK_NAME: &str = "dataviz_schema_migrations";
const SOURCE_COMPATIBILITY: &str = include_str!("../migrations/source_compatibility.json");
const HASH_COLUMN_SQL: &str = "SELECT EXISTS (
                           SELECT 1 FROM information_schema.columns
                           WHERE table_schema='public'
                             AND table_name='schema_migrations'
                             AND column_name='sha256'
                       )";

macro_rules! migration {
    ($version:literal, $file:literal) => {
        ($version, include_str!(concat!("../migrations/", $file)))
    };
}

const MIGRATIONS: [(i64, &str); 37] = [
    migration!(1, "0001_platform.sql"),
    migration!(2, "0002_query_datasets.sql"),
    migration!(3, "0003_credential_scan.sql"),
    migration!(4, "0004_query_semantic_model.sql"),
    migration!(6, "0006_publication_governance.sql"),
    migration!(7, "0007_publication_three_ir.sql"),
    migration!(8, "0008_agent_governance.sql"),
    migration!(9, "0009_knowledge_postgres.sql"),
    migration!(10, "0010_authoring_drafts.sql"),
    migration!(11, "0011_version_authority_fences.sql"),
    migration!(12, "0012_runtime_authority_hardening.sql"),
    migration!(13, "0013_admin_version_delete_boundary.sql"),
    migration!(14, "0014_enterprise_documents.sql"),
    migration!(15, "0015_enterprise_refresh.sql"),
    migration!(16, "0016_enterprise_connector_credentials.sql"),
    migration!(17, "0017_enterprise_connector_credentials_project.sql"),
    migration!(18, "0018_dataset_snapshots.sql"),
    migration!(19, "0019_nullable_legacy_datasets.sql"),
    migration!(20, "0020_job_input_retention.sql"),
    migration!(21, "0021_workspace_catalog.sql"),
    migration!(22, "0022_tabular_refresh.sql"),
    migration!(23, "0023_job_notifications.sql"),
    migration!(24, "0024_version_bookmarks.sql"),
    migration!(25, "0025_enterprise_document_chunks.sql"),
    migration!(26, "0026_enterprise_source_bindings.sql"),
    migration!(27, "0027_data_preparation.sql"),
    migration!(28, "0028_data_role_members.sql"),
    migration!(29, "0029_external_sources.sql"),
    migration!(30, "0030_proposal_document_names.sql"),
    migration!(31, "0031_fair_usage.sql"),
    migration!(32, "0032_upload_links.sql"),
    migration!(33, "0033_principal_emails.sql"),
    migration!(34, "0034_refresh_generations.sql"),
    migration!(35, "0035_source_consistency.sql"),
    migration!(36, "0036_durable_operations.sql"),
    migration!(37, "0037_write_outcomes.sql"),
    migration!(38, "0038_tenant_directory.sql"),
];

fn normalized(source: &str) -> String {
    source.replace("\r\n", "\n").replace('\r', "\n")
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MigrationManifestEntry {
    pub sha256: String,
    pub legacy_sha256: Vec<String>,
}

static MIGRATION_MANIFEST: LazyLock<BTreeMap<i64, String>> = LazyLock::new(|| {
    MIGRATIONS
        .iter()
        .map(|(version, source)| (*version, sha256_hex(normalized(source).as_bytes())))
        .collect()
});

pub fn migration_manifest_entries() -> ServiceResult<BTreeMap<i64, MigrationManifestEntry>> {
    let manifest = LazyLock::force(&MIGRATION_MANIFEST);
    let compatibility = source_compatibility()?;
    let mut entries = BTreeMap::new();
    for (&version, sha256) in manifest {
        let mut legacy = Vec::new();
        if let Some(compatible) = compatibility.get(version.to_string())
            && compatible.get("source_sha256").and_then(Value::as_str) == Some(sha256.as_str())
            && let Some(items) = compatible.get("legacy_sha256").and_then(Value::as_array)
        {
            for item in items {
                if let Some(digest) = item.as_str() {
                    legacy.push(digest.to_owned());
                }
            }
        }
        entries.insert(
            version,
            MigrationManifestEntry {
                sha256: sha256.clone(),
                legacy_sha256: legacy,
            },
        );
    }
    Ok(entries)
}

fn source_compatibility() -> ServiceResult<Value> {
    serde_json::from_str(SOURCE_COMPATIBILITY).map_err(ServiceError::internal)
}

fn migration_digest_matches(
    compatibility: &Value,
    version: i64,
    digest: Option<&str>,
    expected: &str,
) -> bool {
    if digest == Some(expected) {
        return true;
    }
    let Some(compatible) = compatibility.get(version.to_string()) else {
        return false;
    };
    compatible["source_sha256"].as_str() == Some(expected)
        && digest.is_some()
        && compatible["legacy_sha256"]
            .as_array()
            .is_some_and(|legacy| legacy.iter().any(|known| known.as_str() == digest))
}

async fn schema_exists(client: &Client) -> ServiceResult<bool> {
    let row = client
        .query_one(
            "SELECT to_regclass('public.schema_migrations') IS NOT NULL",
            &[],
        )
        .await?;
    Ok(row.try_get(0)?)
}

async fn has_hash_column(client: &Client) -> ServiceResult<bool> {
    Ok(client.query_one(HASH_COLUMN_SQL, &[]).await?.try_get(0)?)
}

async fn recorded_digests(client: &Client) -> ServiceResult<BTreeMap<i64, Option<String>>> {
    let rows = client
        .query(
            "SELECT version::bigint, sha256 FROM schema_migrations AS m
             WHERE version <= $1::bigint OR sha256 IS NULL
                OR NOT COALESCE((to_jsonb(m)->>'minimum_reader')::bigint BETWEEN 36 AND $1::bigint, false)
             ORDER BY version",
            &[&MIGRATIONS.last().unwrap().0],
        )
        .await?;
    let mut digests = BTreeMap::new();
    for row in rows {
        digests.insert(row.try_get(0)?, row.try_get(1)?);
    }
    Ok(digests)
}

async fn applied_versions(client: &Client) -> ServiceResult<BTreeSet<i64>> {
    let rows = client
        .query("SELECT version::bigint FROM schema_migrations", &[])
        .await?;
    let mut versions = BTreeSet::new();
    for row in rows {
        versions.insert(row.try_get(0)?);
    }
    Ok(versions)
}

fn drift(version: i64) -> ServiceError {
    ServiceError::internal(format!("migration {version:04} checksum drift detected"))
}

async fn verify_applied(
    client: &Client,
    expected: &BTreeMap<i64, String>,
    compatibility: &Value,
) -> ServiceResult<()> {
    for (version, digest) in recorded_digests(client).await? {
        let Some(known) = expected.get(&version) else {
            return Err(ServiceError::internal(format!(
                "database contains unknown migration {version:04}"
            )));
        };
        if digest.is_some()
            && !migration_digest_matches(compatibility, version, digest.as_deref(), known)
        {
            return Err(drift(version));
        }
    }
    Ok(())
}

const MIGRATION_LOCK_WAIT: Duration = Duration::from_secs(60);
const MIGRATION_TIMEOUTS: &str = "SET lock_timeout = '5s'; SET statement_timeout = '60s'";
const ABANDONED_SLOT_INDEX: &str = "SELECT EXISTS (SELECT 1 FROM pg_index AS i WHERE i.indexrelid=to_regclass('public.tabular_refresh_runs_generation_slot_key') AND i.indrelid='public.tabular_refresh_runs'::regclass AND NOT i.indisvalid AND NOT EXISTS (SELECT 1 FROM pg_constraint AS c WHERE c.conindid=i.indexrelid))";
const DROP_SLOT_INDEX: &str =
    "DROP INDEX CONCURRENTLY public.tabular_refresh_runs_generation_slot_key";
const SLOT_COLUMNS: &str = "UNIQUE (tenant_id, schedule_id, generation, scheduled_for)";
const ATTACH_SLOT_INDEX: &str = "UNIQUE USING INDEX tabular_refresh_runs_generation_slot_key";
const BUILD_SLOT_INDEX: &str = "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS tabular_refresh_runs_generation_slot_key ON public.tabular_refresh_runs (tenant_id, schedule_id, generation, scheduled_for)";
const VALID_SLOT_INDEX: &str = "SELECT EXISTS (SELECT 1 FROM pg_index WHERE indexrelid='public.tabular_refresh_runs_generation_slot_key'::regclass AND indrelid='public.tabular_refresh_runs'::regclass AND indisvalid AND indisunique AND indpred IS NULL AND indnatts=4 AND indnkeyatts=4 AND ARRAY(SELECT pg_get_indexdef(indexrelid,k,true) FROM generate_series(1,4) AS k) = ARRAY['tenant_id','schedule_id','generation','scheduled_for'])";

async fn migration_sql(client: &Client, version: i64, source: &str) -> ServiceResult<String> {
    let sql = normalized(source);
    if version != 34 {
        return Ok(sql);
    }
    if sql.matches(SLOT_COLUMNS).count() != 1 {
        return Err(drift(version));
    }
    build_slot_index(client).await?;
    Ok(sql.replace(SLOT_COLUMNS, ATTACH_SLOT_INDEX))
}

async fn build_slot_index(client: &Client) -> ServiceResult<()> {
    client
        .batch_execute("SET lock_timeout = 0; SET statement_timeout = 0")
        .await?;
    if client
        .query_one(ABANDONED_SLOT_INDEX, &[])
        .await?
        .try_get::<_, bool>(0)?
    {
        client.batch_execute(DROP_SLOT_INDEX).await?;
    }
    client.batch_execute(BUILD_SLOT_INDEX).await?;
    client.batch_execute(MIGRATION_TIMEOUTS).await?;
    if !client
        .query_one(VALID_SLOT_INDEX, &[])
        .await?
        .try_get::<_, bool>(0)?
    {
        return Err(ServiceError::internal(
            "Refresh slot index is invalid or has the wrong definition",
        ));
    }
    Ok(())
}

async fn run_migrations(client: &Client) -> ServiceResult<()> {
    let expected = LazyLock::force(&MIGRATION_MANIFEST);
    let compatibility = source_compatibility()?;
    let mut applied = BTreeSet::new();
    if schema_exists(client).await? {
        applied = applied_versions(client).await?;
        if has_hash_column(client).await? {
            verify_applied(client, expected, &compatibility).await?;
        }
    }
    for (version, source) in MIGRATIONS {
        if applied.contains(&version) {
            continue;
        }
        if version >= 37 {
            client
                .query_one(
                    "SELECT set_config('dataviz.migration_sha256',$1,false)",
                    &[&expected[&version]],
                )
                .await?;
        }
        client
            .batch_execute(&migration_sql(client, version, source).await?)
            .await?;
        let recorded = client
            .query_opt(
                "SELECT 1 FROM schema_migrations WHERE version::bigint=$1",
                &[&version],
            )
            .await?;
        if recorded.is_none() {
            return Err(ServiceError::internal(format!(
                "migration {version:04} did not record completion"
            )));
        }
    }
    if !has_hash_column(client).await? {
        return Err(ServiceError::internal(
            "schema_migrations.sha256 is required after migration 0012",
        ));
    }
    for (version, digest) in expected {
        client
            .execute(
                "UPDATE schema_migrations SET sha256=$1 WHERE version::bigint=$2 AND sha256 IS NULL",
                &[digest, version],
            )
            .await?;
    }
    let recorded = recorded_digests(client).await?;
    for (version, digest) in expected {
        let Some(actual) = recorded.get(version) else {
            return Err(ServiceError::internal(format!(
                "migration {version:04} is missing after migration run"
            )));
        };
        if !migration_digest_matches(&compatibility, *version, actual.as_deref(), digest) {
            return Err(drift(*version));
        }
    }
    if !recorded.keys().eq(expected.keys()) {
        return Err(ServiceError::internal(
            "database migration set does not match the application manifest",
        ));
    }
    Ok(())
}

async fn schema_is_current(client: &Client) -> ServiceResult<bool> {
    if !schema_exists(client).await? || !has_hash_column(client).await? {
        return Ok(false);
    }
    let expected = LazyLock::force(&MIGRATION_MANIFEST);
    let compatibility = source_compatibility()?;
    let actual = recorded_digests(client).await?;
    Ok(actual.keys().eq(expected.keys())
        && actual
            .iter()
            .zip(expected.values())
            .all(|((version, recorded), digest)| {
                migration_digest_matches(&compatibility, *version, recorded.as_deref(), digest)
            }))
}

impl PostgresStore {
    pub async fn ready(&self) -> ServiceResult<bool> {
        let connection = self.database.connection().await?;
        Ok(schema_is_current(&connection).await.unwrap_or(false))
    }

    pub async fn migrate(&self) -> ServiceResult<()> {
        let connection = self.database.dedicated().await?;
        connection.batch_execute(MIGRATION_TIMEOUTS).await?;
        let started = Instant::now();
        while !connection
            .query_one(
                "SELECT pg_try_advisory_lock(hashtext($1::text))",
                &[&MIGRATION_LOCK_NAME],
            )
            .await?
            .try_get::<_, bool>(0)?
        {
            if started.elapsed() > MIGRATION_LOCK_WAIT {
                return Err(ServiceError::internal("another migration is still running"));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let outcome = run_migrations(&connection).await;
        let unlocked = connection
            .execute(
                "SELECT pg_advisory_unlock(hashtext($1::text))",
                &[&MIGRATION_LOCK_NAME],
            )
            .await;
        if unlocked.is_err() {
            tracing::warn!("migration_unlock_failed");
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires PostgreSQL"]
    async fn readiness_accepts_only_explicitly_compatible_future_writers() {
        let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").unwrap();
        let store = PostgresStore::new(&dsn, crate::StoreOptions::default())
            .await
            .unwrap();
        store.migrate().await.unwrap();
        let client = store.database().dedicated().await.unwrap();
        client
            .batch_execute(
                "BEGIN;
            INSERT INTO schema_migrations(version,sha256,minimum_reader)
            VALUES (1000000,repeat('a',64),36)",
            )
            .await
            .unwrap();
        assert!(schema_is_current(&client).await.unwrap());
        for change in [
            "minimum_reader=NULL",
            "minimum_reader=1000000",
            "minimum_reader=36,sha256=NULL",
        ] {
            client
                .batch_execute(&format!(
                    "UPDATE schema_migrations SET {change} WHERE version=1000000"
                ))
                .await
                .unwrap();
            assert!(!schema_is_current(&client).await.unwrap());
        }
        client.batch_execute("ROLLBACK").await.unwrap();
        assert!(store.ready().await.unwrap());
        store.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL"]
    async fn an_interrupted_refresh_slot_index_is_rebuilt() {
        let dsn = std::env::var("DATAVIZ_TEST_DATABASE_URL").unwrap();
        let store = PostgresStore::new(&dsn, crate::StoreOptions::default())
            .await
            .unwrap();
        store.migrate().await.unwrap();
        let client = store.database().dedicated().await.unwrap();
        let writer = store.database().dedicated().await.unwrap();
        client
            .batch_execute(
                "ALTER TABLE public.tabular_refresh_runs
                 DROP CONSTRAINT tabular_refresh_runs_generation_slot_key;
                 SET lock_timeout = '100ms'",
            )
            .await
            .unwrap();
        writer
            .batch_execute("BEGIN; LOCK TABLE public.tabular_refresh_runs IN ROW EXCLUSIVE MODE")
            .await
            .unwrap();
        assert!(client.batch_execute(BUILD_SLOT_INDEX).await.is_err());
        writer.batch_execute("ROLLBACK").await.unwrap();
        let abandoned = client.query_one(ABANDONED_SLOT_INDEX, &[]).await.unwrap();
        assert!(abandoned.get::<_, bool>(0));
        build_slot_index(&client).await.unwrap();
        build_slot_index(&client).await.unwrap();
        client
            .batch_execute(
                "ALTER TABLE public.tabular_refresh_runs
                 ADD CONSTRAINT tabular_refresh_runs_generation_slot_key
                 UNIQUE USING INDEX tabular_refresh_runs_generation_slot_key",
            )
            .await
            .unwrap();
        let timeout = client.query_one("SHOW lock_timeout", &[]).await.unwrap();
        assert_eq!(timeout.get::<_, &str>(0), "5s");
        store.close().await;
    }

    #[test]
    fn deploy_contracts_match_the_other_reader_and_guard_destructive_rollbacks() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mirror = normalized(
            &std::fs::read_to_string(
                root.join("../../apps/dataviz_blood/packages/store/migration_sources.blood"),
            )
            .unwrap(),
        );
        assert!(mirror.contains(&normalized(SOURCE_COMPATIBILITY)));
        for (version, source) in MIGRATIONS {
            let sql = normalized(source);
            let embedded = format!("priv fn migration_{version:04}() -> str {{\n    r#\"{sql}\"#");
            assert!(
                mirror.contains(&embedded),
                "different embedded migration {version}"
            );
            if version >= 34 {
                let upper = sql
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_uppercase();
                for ddl in upper.split(';').map(str::trim) {
                    if ddl.starts_with("ALTER TABLE ") && ddl.contains(" UNIQUE") {
                        assert!(
                            (version == 34 && ddl.ends_with(&SLOT_COLUMNS.to_uppercase()))
                                || ddl.contains(" UNIQUE USING INDEX "),
                            "build the unique index concurrently before attaching it in {version}"
                        );
                    }
                }
                assert!(
                    upper.contains("SET LOCAL LOCK_TIMEOUT"),
                    "unbounded lock {version}"
                );
                for forbidden in [
                    "DROP TABLE ",
                    "DROP COLUMN ",
                    "RENAME COLUMN ",
                    "TRUNCATE ",
                    "CREATE INDEX ",
                    "CREATE UNIQUE INDEX ",
                ] {
                    assert!(
                        !upper.contains(forbidden),
                        "review blocking or destructive DDL in {version}"
                    );
                }
            }
            if version >= 23 {
                let prefix = format!("rollback_{version:04}_");
                let rollback = std::fs::read_dir(root.join("migrations"))
                    .unwrap()
                    .flatten()
                    .find(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
                    .unwrap();
                let rollback = std::fs::read_to_string(rollback.path()).unwrap();
                assert!(rollback.contains("SET LOCAL lock_timeout"));
                assert!(rollback.contains(&format!("IS DISTINCT FROM {version} THEN")));
                if let Some(drop) = rollback
                    .find("DROP TABLE")
                    .or_else(|| rollback.find("DROP COLUMN"))
                {
                    for guard in [
                        "SET LOCAL row_security = off",
                        "LOCK TABLE",
                        "IF EXISTS (SELECT 1",
                        "RAISE EXCEPTION",
                    ] {
                        assert!(
                            rollback[..drop].contains(guard),
                            "unguarded rollback {version}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn manifest_digests_ignore_checkout_line_endings() {
        assert_eq!(normalized("a\r\nb\rc\n"), "a\nb\nc\n");
        let manifest = LazyLock::force(&MIGRATION_MANIFEST);
        assert_eq!(manifest.len(), 37);
        let compatibility = source_compatibility().unwrap();
        for version in [1i64, 2, 3, 4, 6, 7, 12, 18, 22] {
            assert_eq!(
                compatibility[version.to_string()]["source_sha256"].as_str(),
                manifest.get(&version).map(String::as_str),
                "migration {version}"
            );
        }
    }

    #[test]
    fn cached_digests_match_sources_and_reject_tampering() {
        let compatibility = source_compatibility().unwrap();
        let tampered = "0".repeat(64);
        for (version, source) in MIGRATIONS {
            let expected = &MIGRATION_MANIFEST[&version];
            assert_eq!(expected, &sha256_hex(normalized(source).as_bytes()));
            assert!(!migration_digest_matches(
                &compatibility,
                version,
                Some(&tampered),
                expected
            ));
        }
    }

    #[test]
    fn only_reviewed_legacy_digests_are_accepted() {
        let compatibility = source_compatibility().unwrap();
        let expected = MIGRATION_MANIFEST[&1].clone();
        let legacy = "acef3cd5c876b4b06ce64b6cdb8a2bfb100962119bb48138fd76f420a7c7a277";
        assert!(migration_digest_matches(
            &compatibility,
            1,
            Some(legacy),
            &expected
        ));
        assert!(!migration_digest_matches(
            &compatibility,
            2,
            Some(legacy),
            &expected
        ));
        assert!(!migration_digest_matches(
            &compatibility,
            1,
            None,
            &expected
        ));
        assert!(!migration_digest_matches(
            &compatibility,
            27,
            Some(legacy),
            &expected
        ));
    }
}
