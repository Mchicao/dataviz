use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use dataviz_service_core::{ServiceError, ServiceResult, SharedObjects};
use dataviz_service_sources as sources;
use serde::Deserialize;

use crate::adapters::{
    AuthorizationAdapter, DurablePrincipalResolver, ManagedTabularImportExecutor,
    PostgresStoreAdapter, SourceFreshnessAdapter, StoreVersionRuntimeAdapter,
};
use crate::runtime::Runtime;
use crate::web::snapshots;

const SOURCES_FILE: &str = "DATAVIZ_POSTGRES_SOURCES_FILE";
const SECRETS_DIRECTORY: &str = "DATAVIZ_POSTGRES_SOURCES_SECRETS_DIR";
const AUTHORITIES_FILE: &str = "ca.pem";
const DEFAULT_SECRETS_DIRECTORY: &str = "/run/secrets";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    sources: Vec<sources::PostgresSourceProfile>,
}

struct MountedSecrets {
    directory: PathBuf,
}

#[async_trait]
impl sources::SecretResolver for MountedSecrets {
    async fn resolve(&self, reference: &sources::CredentialRef) -> ServiceResult<String> {
        if reference.value.split('/').any(|part| part.starts_with('.')) {
            return Err(ServiceError::bad_request("Invalid credential reference"));
        }
        let secret = tokio::fs::read_to_string(self.directory.join(&reference.value))
            .await
            .map_err(ServiceError::internal)?;
        Ok(secret.trim_end_matches(['\r', '\n']).to_owned())
    }
}

pub fn directory_from_environment() -> Result<Option<Arc<sources::PostgresSourceDirectory>>, String>
{
    let Some(path) = std::env::var_os(SOURCES_FILE).filter(|path| !path.is_empty()) else {
        return Ok(None);
    };
    let secrets = std::env::var_os(SECRETS_DIRECTORY)
        .map_or_else(|| PathBuf::from(DEFAULT_SECRETS_DIRECTORY), PathBuf::from);
    load_directory(Path::new(&path), secrets).map(Some)
}

pub fn load_directory(
    catalog: &Path,
    secrets: PathBuf,
) -> Result<Arc<sources::PostgresSourceDirectory>, String> {
    let text = std::fs::read_to_string(catalog)
        .map_err(|_| format!("{SOURCES_FILE} could not be read"))?;
    let catalog: Catalog = serde_json::from_str(&text)
        .map_err(|error| format!("{SOURCES_FILE} is not a valid source catalog: {error}"))?;
    let authorities = secrets.join(AUTHORITIES_FILE);
    let factory = if authorities.exists() {
        sources::VerifiedTlsPostgresFactory::trusting(&authorities)
    } else {
        sources::VerifiedTlsPostgresFactory::new()
    }
    .map_err(|error| error.message)?;
    let directory = sources::PostgresSourceDirectory::new(
        catalog.sources,
        Arc::new(MountedSecrets { directory: secrets }),
        Arc::new(factory),
    )
    .map_err(|error| format!("{SOURCES_FILE}: {}", error.message))?;
    Ok(Arc::new(directory))
}

pub fn managed_service(
    runtime: &Runtime,
    store: Arc<PostgresStoreAdapter>,
    objects: SharedObjects,
) -> Arc<sources::ManagedSourcesService> {
    let freshness = SourceFreshnessAdapter::new(objects);
    Arc::new(
        sources::ManagedSourcesService::new(
            runtime.store.database().clone(),
            Arc::new(snapshots::Snapshots::new(runtime.storage.clone())),
            Arc::new(StoreVersionRuntimeAdapter::new()),
        )
        .with_lifecycle(store)
        .with_freshness(Arc::new(freshness))
        .with_query_row_limit(runtime.store.max_query_rows() as usize, true),
    )
}

pub fn refresh_service(
    runtime: &Runtime,
    managed: Arc<sources::ManagedSourcesService>,
    directory: Arc<sources::PostgresSourceDirectory>,
    authorization: Arc<AuthorizationAdapter>,
    store: Arc<PostgresStoreAdapter>,
) -> Arc<sources::TabularRefreshService> {
    Arc::new(sources::TabularRefreshService::new(
        Arc::new(sources::PgTabularRefreshRepository::new(
            runtime.store.database().clone(),
        )),
        directory.clone(),
        authorization,
        Arc::new(DurablePrincipalResolver::new(store)),
        Arc::new(ManagedTabularImportExecutor::new(managed, directory)),
        true,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sources::SecretResolver;

    fn source(sslmode: &str) -> serde_json::Value {
        json!({
            "tenant_id": "tenant-a",
            "project_id": "project-a",
            "profile_id": "sales",
            "label": "Sales",
            "allowed_principals": ["*"],
            "config": {
                "host": "warehouse.example", "port": 5432, "database": "sales",
                "username": "reader", "credential_ref": {"value": "sales_password"},
                "connect_timeout_seconds": 5.0, "sslmode": sslmode,
            },
            "schema_name": "public",
            "table_name": "orders",
            "projection": [
                {"name": "id", "physical_type": "int64", "nullable": false},
                {"name": "amount", "physical_type": "decimal", "nullable": true, "precision": 12, "scale": 2},
            ],
            "max_rows": 1000,
            "max_bytes": 1_000_000,
            "max_seconds": 10.0,
        })
    }

    #[tokio::test]
    async fn catalogs_list_their_sources_and_read_mounted_secrets() {
        let folder = tempfile::tempdir().unwrap();
        let catalog = folder.path().join("sources.json");
        std::fs::write(folder.path().join("sales_password"), "s3cret\n").unwrap();
        std::fs::write(
            &catalog,
            json!({"sources": [source("verify-full")]}).to_string(),
        )
        .unwrap();
        let directory = load_directory(&catalog, folder.path().to_owned()).unwrap();
        let listed = |project| directory.available("tenant-a", project, "ana").unwrap();
        assert_eq!(listed("project-a")[0]["name"], "Sales");
        assert!(listed("project-b").is_empty());

        let secrets = MountedSecrets {
            directory: folder.path().join("nested"),
        };
        let reference = |value: &str| sources::CredentialRef::new(value).unwrap();
        assert!(
            secrets
                .resolve(&reference("a/../../sales_password"))
                .await
                .is_err()
        );
        let secrets = MountedSecrets {
            directory: folder.path().to_owned(),
        };
        assert_eq!(
            secrets.resolve(&reference("sales_password")).await.unwrap(),
            "s3cret"
        );
    }

    #[test]
    fn catalogs_without_verified_tls_or_with_unknown_settings_stop_the_start() {
        let folder = tempfile::tempdir().unwrap();
        let catalog = folder.path().join("sources.json");
        for content in [
            json!({"sources": [source("disable")]}),
            json!({"sources": [], "password": "x"}),
        ] {
            std::fs::write(&catalog, content.to_string()).unwrap();
            assert!(load_directory(&catalog, folder.path().to_owned()).is_err());
        }
        std::fs::write(&catalog, json!({"sources": []}).to_string()).unwrap();
        assert!(load_directory(&catalog, folder.path().to_owned()).is_ok());
        std::fs::write(folder.path().join("ca.pem"), "not a certificate").unwrap();
        assert!(load_directory(&catalog, folder.path().to_owned()).is_err());
    }
}
