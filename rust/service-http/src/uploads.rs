use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use axum::{body::Body, http::HeaderMap, response::Response};
use dataviz_service_core::{Permission, Scope, ServiceError, ServiceResult, SharedObjects};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::{http::*, router::Context, upload_links::Claim};

pub const MAX_UPLOAD_BYTES: usize = 1024 * 1024 * 1024;
pub(crate) const MAX_UPLOAD_TIME: Duration = Duration::from_secs(1_800);
const SIGNATURE_BYTES: usize = 64;
const UPLOADS_AT_ONCE: usize = 4;
const UPLOADS_PER_TENANT: usize = 2;
pub(crate) const PREPARATIONS_AT_ONCE: usize = 2;
const CSV_IMPORTS_PER_TENANT: usize = 1;
const FAILED: &str = "UPLOAD_FAILED";

pub struct Uploads {
    pub objects: SharedObjects,
    pub staging: PathBuf,
}

pub(crate) struct TenantSlots {
    used: Mutex<HashMap<String, usize>>,
    at_once: usize,
    per_tenant: usize,
}

pub(crate) struct TenantSlot<'a> {
    slots: &'a TenantSlots,
    tenant: &'a str,
}

impl TenantSlots {
    fn new(at_once: usize, per_tenant: usize) -> Self {
        Self {
            used: Mutex::default(),
            at_once,
            per_tenant,
        }
    }

    pub(crate) fn uploads() -> Self {
        Self::new(UPLOADS_AT_ONCE, UPLOADS_PER_TENANT)
    }

    pub(crate) fn csv_imports() -> Self {
        Self::new(PREPARATIONS_AT_ONCE, CSV_IMPORTS_PER_TENANT)
    }

    fn used(&self) -> MutexGuard<'_, HashMap<String, usize>> {
        self.used.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn try_acquire<'a>(&'a self, tenant: &'a str) -> Option<TenantSlot<'a>> {
        let mut used = self.used();
        let own = used.get(tenant).copied().unwrap_or(0);
        if own >= self.per_tenant || used.values().sum::<usize>() >= self.at_once {
            return None;
        }
        used.insert(tenant.to_owned(), own + 1);
        Some(TenantSlot {
            slots: self,
            tenant,
        })
    }
}

impl Drop for TenantSlot<'_> {
    fn drop(&mut self) {
        let mut used = self.slots.used();
        if let Some(own) = used.get_mut(self.tenant) {
            *own -= 1;
            if *own == 0 {
                used.remove(self.tenant);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Format {
    extension: &'static str,
    pub kind: &'static str,
}

pub(crate) fn format(name: &str) -> ServiceResult<Format> {
    if !(1..=255).contains(&name.chars().count())
        || name.trim() != name
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
    {
        return Err(invalid("UPLOAD_NAME_INVALID"));
    }
    let extension = name
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    [
        ("twb", "tableau"),
        ("twbx", "tableau"),
        ("pbix", "power_bi"),
        ("pbit", "power_bi"),
        ("zip", "power_bi"),
    ]
    .into_iter()
    .find(|(known, _)| *known == extension)
    .map(|(extension, kind)| Format { extension, kind })
    .ok_or_else(|| error(415, "UPLOAD_TYPE_UNSUPPORTED"))
}

fn matches_content(format: Format, start: &[u8]) -> bool {
    if format.extension != "twb" {
        return start.starts_with(b"PK\x03\x04");
    }
    start
        .strip_prefix(b"\xEF\xBB\xBF")
        .unwrap_or(start)
        .trim_ascii_start()
        .starts_with(b"<")
}

fn failed(cause: impl std::fmt::Display) -> ServiceError {
    tracing::error!(%cause, "source upload failed");
    error(500, FAILED)
}

async fn receive(
    headers: &HeaderMap,
    body: Body,
    limit: usize,
    file: &mut tokio::fs::File,
    mut claim: Option<&mut Claim>,
) -> ServiceResult<(u64, Vec<u8>)> {
    check_length(headers, limit)?;
    let mut stream = body.into_data_stream();
    let mut start = Vec::with_capacity(SIGNATURE_BYTES);
    let mut size = 0usize;
    while let Some(chunk) = next_chunk(&mut stream, MAX_SILENCE).await? {
        size = size
            .checked_add(chunk.len())
            .filter(|size| *size <= limit)
            .ok_or_else(too_large)?;
        let missing = SIGNATURE_BYTES - start.len();
        start.extend_from_slice(&chunk[..chunk.len().min(missing)]);
        file.write_all(&chunk).await.map_err(failed)?;
        if let Some(claim) = claim.as_deref_mut() {
            claim.renew().await?;
        }
    }
    file.flush().await.map_err(failed)?;
    Ok((size as u64, start))
}

pub(crate) struct Stored {
    pub key: String,
    pub size: u64,
}

impl Stored {
    pub async fn reply(&self, name: &str, format: Format) -> ServiceResult<Response> {
        reply(
            201,
            json!({
                "source_key": self.key,
                "source_name": name,
                "source_kind": format.kind,
                "size_bytes": self.size,
            }),
        )
        .await
    }
}

impl Context {
    pub(crate) fn uploads(&self) -> ServiceResult<&Uploads> {
        self.app
            .uploads
            .as_ref()
            .ok_or_else(|| unavailable("UPLOADS_UNAVAILABLE"))
    }

    pub(crate) fn upload_slot(&self) -> ServiceResult<TenantSlot<'_>> {
        self.app
            .upload_slots
            .try_acquire(&self.p.tenant_id)
            .ok_or_else(|| error(429, "UPLOADS_BUSY"))
    }

    pub(crate) async fn store_upload(
        &self,
        format: Format,
        body: Body,
        mut claim: Option<&mut Claim>,
    ) -> ServiceResult<Stored> {
        let uploads = self.uploads()?;
        tokio::fs::create_dir_all(&uploads.staging)
            .await
            .map_err(failed)?;
        let staging = uploads.staging.clone();
        let staged = blocking(move || {
            tempfile::Builder::new()
                .prefix("upload-")
                .tempfile_in(staging)
                .map_err(failed)
        })
        .await?;
        let mut file = tokio::fs::File::from_std(staged.reopen().map_err(failed)?);
        let (size, start) = tokio::time::timeout(
            MAX_UPLOAD_TIME,
            receive(
                &self.headers,
                body,
                MAX_UPLOAD_BYTES,
                &mut file,
                claim.as_deref_mut(),
            ),
        )
        .await
        .map_err(|_| timed_out())??;
        drop(file);
        if size == 0 {
            return Err(invalid("UPLOAD_EMPTY"));
        }
        if !matches_content(format, &start) {
            return Err(invalid("UPLOAD_CONTENT_INVALID"));
        }
        self.unexpired()?;
        self.authorize(Permission::Write).await?;
        if let Some(claim) = claim {
            claim.hold_for_storage().await?;
        }
        let key = format!(
            "{}/uploads/{}/{}/{}.{}",
            self.p.tenant_id,
            self.project(),
            hex::encode(Sha256::digest(self.p.id.as_bytes())),
            Uuid::new_v4(),
            format.extension
        );
        if !uploads
            .objects
            .put_file_if_absent(&key, staged.path(), size)
            .await?
        {
            return Err(failed("generated upload key already exists"));
        }
        Ok(Stored { key, size })
    }

    pub(crate) async fn upload(&self, body: Body) -> ServiceResult<Response> {
        if !self.worker_admission_required() {
            self.scope(&[Scope::Write, Scope::Run])?;
            self.authorize(Permission::Write).await?;
        }
        self.query_keys(&["name"], "UPLOAD_NAME_INVALID")?;
        let name = self.param("name").unwrap_or_default();
        let format = format(name)?;
        self.uploads()?;
        let _slot = self.upload_slot()?;
        self.store_upload(format, body, None)
            .await?
            .reply(name, format)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_choose_the_source_kind_and_never_carry_paths() {
        for (name, kind) in [
            ("Ventas 2026.twbx", "tableau"),
            ("a.TWB", "tableau"),
            ("report.pbix", "power_bi"),
            ("template.pbit", "power_bi"),
            ("project.zip", "power_bi"),
        ] {
            assert_eq!(format(name).ok().map(|format| format.kind), Some(kind));
        }
        for (name, status) in [
            ("", 400),
            (" a.twb", 400),
            ("../a.twb", 400),
            ("a\\b.twb", 400),
            ("a\n.twb", 400),
            ("a.exe", 415),
            (".twb", 415),
            ("twbx", 415),
        ] {
            assert_eq!(format(name).err().map(|error| error.status), Some(status));
        }
    }

    #[test]
    fn content_must_match_the_extension() {
        let of = |name: &str, start: &[u8]| matches_content(format(name).unwrap(), start);
        assert!(of("a.twb", b"\xEF\xBB\xBF\r\n<?xml version='1.0'?>"));
        assert!(of("a.pbix", b"PK\x03\x04rest"));
        assert!(!of("a.twb", b"PK\x03\x04rest"));
        assert!(!of("a.twbx", b"<workbook/>"));
        assert!(!of("a.zip", b"MZ"));
    }

    #[test]
    fn one_tenant_never_takes_every_upload_slot() {
        let slots = TenantSlots::uploads();
        let first = slots.try_acquire("a").unwrap();
        let _second = slots.try_acquire("a").unwrap();
        assert!(slots.try_acquire("a").is_none());
        let _others = [
            slots.try_acquire("b").unwrap(),
            slots.try_acquire("c").unwrap(),
        ];
        assert!(slots.try_acquire("d").is_none());
        drop(first);
        assert!(slots.try_acquire("d").is_some());
        assert!(slots.try_acquire("a").is_some());
        assert_eq!(slots.used().len(), 3);
    }

    #[test]
    fn one_tenant_never_takes_every_csv_import_slot() {
        let slots = TenantSlots::csv_imports();
        let first = slots.try_acquire("a").unwrap();
        assert!(slots.try_acquire("a").is_none());
        let _other = slots.try_acquire("b").unwrap();
        assert!(slots.try_acquire("c").is_none());
        drop(first);
        assert!(slots.try_acquire("a").is_some());
    }

    #[tokio::test]
    async fn receiving_stops_at_the_limit() {
        let staged = tempfile::NamedTempFile::new().unwrap();
        let mut file = tokio::fs::File::from_std(staged.reopen().unwrap());
        let headers = HeaderMap::new();
        let refused = receive(&headers, Body::from("12345"), 4, &mut file, None).await;
        assert_eq!(refused.unwrap_err().status, 413);
        let (size, start) = receive(&headers, Body::from("1234"), 4, &mut file, None)
            .await
            .unwrap();
        assert_eq!((size, start.as_slice()), (4, b"1234".as_slice()));
    }
}
