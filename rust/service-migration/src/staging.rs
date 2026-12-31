use std::fs::{self, Metadata};
use std::io;
use std::path::Path;
use std::time::Duration;

use dataviz_pycompat::scalar_text;
use dataviz_service_core::{Job, ObjectBackend, ServiceError, ServiceResult, SharedObjects};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::errors::{artifact_immutable, invalid_migration_source, migration_input_error};
use crate::paths::suffix;

pub fn source_key<'a>(tenant_id: &str, value: Option<&'a Value>) -> ServiceResult<&'a str> {
    let key = value
        .and_then(Value::as_str)
        .filter(|key| !key.contains('\\') && !key.chars().any(|character| character < ' '))
        .ok_or_else(invalid_migration_source)?;
    if key.split('/').any(|part| matches!(part, "" | "." | ".."))
        || key.split('/').next() != Some(tenant_id)
    {
        return Err(invalid_migration_source());
    }
    Ok(key)
}

pub fn validate_migration_source<'a>(
    tenant_id: &str,
    project_id: &str,
    value: Option<&'a Value>,
    actor_id: Option<&Value>,
) -> ServiceResult<&'a str> {
    let key = source_key(tenant_id, value)?;
    let parts: Vec<_> = key.split('/').collect();
    if project_id.is_empty() || parts.get(..2) != Some(&[tenant_id, "uploads"][..]) {
        return Err(invalid_migration_source());
    }
    let actor = actor_id
        .and_then(Value::as_str)
        .filter(|actor| !actor.is_empty());
    match (parts.get(2..), actor) {
        (Some([proj, _]), _) if *proj == project_id => Ok(key),
        (Some([proj, owner, _]), Some(actor))
            if *proj == project_id && **owner == hex::encode(Sha256::digest(actor.as_bytes())) =>
        {
            Ok(key)
        }
        (Some(["_workspace", workspace, owner, _]), Some(actor))
            if *workspace == tenant_id
                && **owner == hex::encode(Sha256::digest(actor.as_bytes())) =>
        {
            Ok(key)
        }
        _ => Err(invalid_migration_source()),
    }
}

pub fn tableau_suffix(source_name: &str) -> ServiceResult<String> {
    let suffix = suffix(source_name);
    if matches!(suffix.as_str(), ".twb" | ".twbx") {
        return Ok(suffix);
    }
    Err(migration_input_error(
        "FORMAT",
        "The source must be a Tableau TWB or TWBX file.",
    ))
}

pub fn powerbi_suffix(source_name: &str) -> ServiceResult<String> {
    let suffix = suffix(source_name);
    if matches!(suffix.as_str(), ".pbit" | ".pbix" | ".zip") {
        return Ok(suffix);
    }
    Err(migration_input_error(
        "FORMAT",
        "Power BI imports require PBIX, PBIT, or a ZIP containing one PBIP/PbixProj project.",
    ))
}

pub fn input_text(input: &Map<String, Value>, key: &str) -> String {
    input.get(key).and_then(scalar_text).unwrap_or_default()
}

pub async fn download_source(
    objects: &SharedObjects,
    key: &str,
    destination: &Path,
    max_bytes: u64,
) -> ServiceResult<()> {
    match objects.download_to(key, destination, max_bytes).await {
        Ok(_) => Ok(()),
        Err(error) if error.status == 400 => Err(migration_input_error(
            "TOO_LARGE",
            "The source exceeds the configured size limit.",
        )),
        Err(error) => Err(error),
    }
}

pub async fn put_immutable(
    objects: &dyn ObjectBackend,
    key: &str,
    payload: &[u8],
) -> ServiceResult<()> {
    if objects.put_if_absent(key, payload).await? {
        return Ok(());
    }
    match objects.get(key).await {
        Ok(existing) if existing == payload => Ok(()),
        _ => Err(artifact_immutable()),
    }
}

async fn stage_under(
    objects: &SharedObjects,
    prefix: &str,
    files: &[(String, &[u8])],
) -> ServiceResult<Vec<String>> {
    let mut keys = Vec::with_capacity(files.len());
    for (relative, content) in files {
        let key = format!("{prefix}/{relative}");
        put_immutable(objects.as_ref(), &key, content).await?;
        keys.push(key);
    }
    Ok(keys)
}

pub async fn stage_artifacts(
    objects: &SharedObjects,
    job: &Job,
    files: &[(String, &[u8])],
) -> ServiceResult<Vec<String>> {
    let prefix = format!(
        "{}/projects/{}/versions/{}/staging/{}",
        job.tenant_id, job.project_id, job.version_id, job.id
    );
    match stage_under(objects, &prefix, files).await {
        Err(error) if error.code == artifact_immutable().code => {
            let retry = format!("{prefix}/retry-{}", Uuid::new_v4().simple());
            stage_under(objects, &retry, files).await
        }
        staged => staged,
    }
}

pub fn temporary_directory(prefix: &str) -> ServiceResult<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir()
        .map_err(ServiceError::internal)
}

const ABANDONED_AFTER: Duration = Duration::from_secs(24 * 3600);
const ABANDONED_UPLOAD_AFTER: Duration = Duration::from_secs(2 * 3600);

pub fn remove_abandoned_directories(root: &Path) -> usize {
    remove_abandoned_directories_older_than(root, ABANDONED_AFTER)
}

fn remove_abandoned_directories_older_than(root: &Path, older_than: Duration) -> usize {
    remove_abandoned(root, "dataviz-", older_than, Metadata::is_dir, |path| {
        fs::remove_dir_all(path)
    })
}

pub fn remove_abandoned_uploads(root: &Path) -> usize {
    remove_abandoned_uploads_older_than(root, ABANDONED_UPLOAD_AFTER)
}

fn remove_abandoned_uploads_older_than(root: &Path, older_than: Duration) -> usize {
    remove_abandoned(root, "upload-", older_than, Metadata::is_file, |path| {
        fs::remove_file(path)
    })
}

fn remove_abandoned(
    root: &Path,
    prefix: &str,
    older_than: Duration,
    is_expected: fn(&Metadata) -> bool,
    remove: fn(&Path) -> io::Result<()>,
) -> usize {
    let Ok(entries) = fs::read_dir(root) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            entry.file_name().to_string_lossy().starts_with(prefix)
                && fs::symlink_metadata(entry.path()).is_ok_and(|data| {
                    is_expected(&data)
                        && data
                            .modified()
                            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > older_than))
                })
                && remove(&entry.path()).is_ok()
        })
        .count()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dataviz_service_core::MemoryObjects;
    use serde_json::json;

    use super::*;

    #[test]
    fn source_key_rejects_cross_tenant_and_traversal() {
        for value in [
            Value::Null,
            json!(""),
            json!(7),
            json!("/tenant-a/source.twbx"),
            json!("tenant-b/source.twbx"),
            json!("tenant-a/../source.twbx"),
            json!("tenant-a\\source.twbx"),
            json!("tenant-a/a\nb"),
        ] {
            let error = source_key("tenant-a", Some(&value)).unwrap_err();
            assert_eq!(
                (error.status, error.code.as_str()),
                (422, "INVALID_MIGRATION_INPUT")
            );
        }
        assert!(source_key("tenant-a", None).is_err());
    }

    #[test]
    fn source_belongs_to_the_project_and_its_uploader() {
        let check = |key: &str, actor: Option<&str>| {
            validate_migration_source(
                "tenant-a",
                "project-a",
                Some(&json!(key)),
                actor.map(Value::from).as_ref(),
            )
            .is_ok()
        };
        let owner = "2bd806c97f0e00af1a1fc3328fa763a9269723c8db8fac4f93af71db186d6e90";
        assert!(check("tenant-a/uploads/project-a/source.zip", None));
        assert!(!check("tenant-a/uploads/project-b/source.zip", None));
        assert!(check(
            &format!("tenant-a/uploads/project-a/{owner}/source.zip"),
            Some("alice")
        ));
        assert!(!check(
            &format!("tenant-a/uploads/project-a/{owner}/source.zip"),
            Some("bob")
        ));
        assert!(!check(
            &format!("tenant-a/uploads/project-a/{owner}/source.zip"),
            None
        ));
        assert!(check(
            &format!("tenant-a/uploads/_workspace/tenant-a/{owner}/source.twbx"),
            Some("alice")
        ));
        assert!(!check(
            &format!("tenant-a/uploads/_workspace/tenant-a/{owner}/source.twbx"),
            Some("bob")
        ));
        assert!(!check(
            &format!("tenant-a/uploads/_workspace/tenant-b/{owner}/source.twbx"),
            Some("alice")
        ));
        assert!(!check(
            &format!("tenant-a/uploads/_workspace/tenant-a/{owner}/source.twbx"),
            None
        ));
    }

    #[tokio::test]
    async fn artifacts_are_replayable_but_never_replaced() {
        let objects = MemoryObjects::default();
        put_immutable(&objects, "key", b"first").await.unwrap();
        put_immutable(&objects, "key", b"first").await.unwrap();
        let error = put_immutable(&objects, "key", b"second").await.unwrap_err();
        assert_eq!(error.code, "ARTIFACT_IMMUTABLE");
        assert_eq!(objects.get("key").await.unwrap(), b"first");
    }

    #[tokio::test]
    async fn oversized_sources_are_rejected_with_a_safe_message() {
        let objects: SharedObjects = Arc::new(MemoryObjects::default());
        objects.put_if_absent("key", b"12345").await.unwrap();
        let directory = temporary_directory("dataviz-test-").unwrap();
        let target = directory.path().join("source");
        let error = download_source(&objects, "key", &target, 4)
            .await
            .unwrap_err();
        assert_eq!(
            error.message,
            "The source exceeds the configured size limit."
        );
        download_source(&objects, "key", &target, 5).await.unwrap();
    }

    #[test]
    fn only_abandoned_service_directories_are_removed() {
        let directory = temporary_directory("dataviz-abandoned-").unwrap();
        let root = directory.path();
        let abandoned = root.join("dataviz-job");
        let other = root.join("other");
        let file = root.join("dataviz-file");
        fs::create_dir_all(abandoned.join("nested")).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(&file, b"keep").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(remove_abandoned_directories(root), 0);
        assert!(abandoned.exists());
        assert_eq!(
            remove_abandoned_directories_older_than(root, Duration::from_millis(5)),
            1
        );
        assert!(!abandoned.exists());
        assert!(other.exists());
        assert!(file.exists());
    }

    #[test]
    fn only_abandoned_upload_files_are_removed() {
        let directory = temporary_directory("dataviz-uploads-").unwrap();
        let root = directory.path();
        let upload = root.join("upload-abandoned");
        let keep = root.join("other-file");
        let nested = root.join("upload-dir");
        fs::write(&upload, b"partial").unwrap();
        fs::write(&keep, b"keep").unwrap();
        fs::create_dir(&nested).unwrap();
        assert_eq!(remove_abandoned_uploads(root), 0);
        assert!(upload.exists());
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(
            remove_abandoned_uploads_older_than(root, Duration::from_millis(5)),
            1
        );
        assert!(!upload.exists());
        assert!(keep.exists());
        assert!(nested.exists());
    }
}
