use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dataviz_service_core::{ObjectBackend, ServiceError, ServiceResult};
use futures_util::TryStreamExt;
use object_store::{
    ClientOptions, Error, ObjectStore, ObjectStoreExt, PutMode, RetryConfig,
    aws::{AmazonS3, AmazonS3Builder, Checksum},
    multipart::MultipartStore,
    path::Path as Key,
};
use std::{collections::BTreeMap, path::Path};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

pub struct S3Objects {
    client: AmazonS3,
    completion: AmazonS3,
}

fn key(value: &str) -> ServiceResult<Key> {
    Key::parse(value)
        .ok()
        .filter(|p| !value.is_empty() && p.as_ref() == value)
        .ok_or_else(|| ServiceError::bad_request("Invalid object key"))
}
fn failure(_: impl std::fmt::Display) -> ServiceError {
    ServiceError::internal("object storage operation failed")
}
fn read_error(e: Error, path: &str) -> ServiceError {
    match e {
        Error::NotFound { .. } => ServiceError::not_found("object", path),
        other => failure(other),
    }
}
fn created<T>(r: object_store::Result<T>) -> ServiceResult<bool> {
    match r {
        Ok(_) => Ok(true),
        Err(Error::AlreadyExists { .. } | Error::Precondition { .. }) => Ok(false),
        Err(e) => Err(failure(e)),
    }
}
fn mismatch() -> ServiceError {
    ServiceError::bad_request("Object size mismatch")
}
fn over_budget() -> ServiceError {
    ServiceError::bad_request("Object exceeds download budget")
}

impl S3Objects {
    pub fn new(
        bucket: &str,
        endpoint: &str,
        access: &str,
        secret: &str,
        region: &str,
        allow_http: bool,
    ) -> ServiceResult<Self> {
        let parsed = Url::parse(endpoint)
            .ok()
            .filter(|url| {
                url.host_str().is_some()
                    && (url.scheme() == "https" || allow_http && url.scheme() == "http")
                    && endpoint.contains("://")
            })
            .ok_or_else(|| {
                ServiceError::bad_request("S3 endpoint must be an explicit HTTPS URL")
            })?;
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(ServiceError::bad_request(
                "S3 endpoint must not contain credentials, query or fragment",
            ));
        }
        if bucket.is_empty() || access.is_empty() || secret.is_empty() {
            return Err(ServiceError::bad_request(
                "S3 bucket and credentials are required",
            ));
        }
        let builder = || {
            AmazonS3Builder::new()
                .with_bucket_name(bucket)
                .with_endpoint(endpoint.trim_end_matches('/'))
                .with_access_key_id(access)
                .with_secret_access_key(secret)
                .with_region(region)
                .with_virtual_hosted_style_request(false)
                .with_disable_bulk_delete(true)
                .with_retry(RetryConfig {
                    max_retries: 0,
                    ..Default::default()
                })
        };
        let client = builder()
            .with_allow_http(allow_http)
            .with_checksum_algorithm(Checksum::SHA256)
            .build()
            .map_err(failure)?;
        let mut headers = ClientOptions::new()
            .get_default_headers()
            .cloned()
            .unwrap_or_default();
        headers.insert("if-none-match", "*".parse().map_err(failure)?);
        let options = ClientOptions::new()
            .with_allow_http(allow_http)
            .with_default_headers(headers);
        let completion = builder()
            .with_client_options(options)
            .build()
            .map_err(failure)?;
        Ok(Self { client, completion })
    }
}

#[async_trait]
impl ObjectBackend for S3Objects {
    async fn put_if_absent(&self, path: &str, data: &[u8]) -> ServiceResult<bool> {
        created(
            self.client
                .put_opts(&key(path)?, data.to_vec().into(), PutMode::Create.into())
                .await,
        )
    }
    async fn get(&self, path: &str) -> ServiceResult<Vec<u8>> {
        Ok(self
            .client
            .get(&key(path)?)
            .await
            .map_err(|e| read_error(e, path))?
            .bytes()
            .await
            .map_err(failure)?
            .to_vec())
    }
    async fn exists(&self, path: &str) -> ServiceResult<bool> {
        match self.client.head(&key(path)?).await {
            Ok(_) => Ok(true),
            Err(Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(failure(e)),
        }
    }
    async fn delete(&self, path: &str) -> ServiceResult<()> {
        if !self.exists(path).await? {
            return Err(ServiceError::not_found("object", path));
        }
        self.client
            .delete(&key(path)?)
            .await
            .map_err(|e| read_error(e, path))
    }
    async fn list(&self, prefix: &str) -> ServiceResult<Vec<String>> {
        Ok(self.list_uploaded(prefix).await?.into_keys().collect())
    }
    async fn list_uploaded(&self, prefix: &str) -> ServiceResult<BTreeMap<String, DateTime<Utc>>> {
        let parent = prefix.rsplit_once('/').map(|(p, _)| key(p)).transpose()?;
        let mut stream = self.client.list(parent.as_ref());
        let mut entries = BTreeMap::new();
        while let Some(meta) = stream.try_next().await.map_err(failure)? {
            if meta.location.as_ref().starts_with(prefix) {
                entries.insert(meta.location.to_string(), meta.last_modified);
            }
        }
        Ok(entries)
    }
    async fn ready(&self) -> bool {
        self.client.list(None).try_next().await.is_ok()
    }
    async fn put_file_if_absent(
        &self,
        path: &str,
        source: &Path,
        size: u64,
    ) -> ServiceResult<bool> {
        let k = key(path)?;
        let part = (8 * 1024 * 1024).max(size.div_ceil(10000));
        let mut file = tokio::fs::File::open(source).await.map_err(failure)?;
        if file.metadata().await.map_err(failure)?.len() != size || part > 5 * 1024 * 1024 * 1024 {
            return Err(mismatch());
        }
        if size < part {
            let mut bytes = vec![0; size as usize];
            file.read_exact(&mut bytes).await.map_err(|_| mismatch())?;
            if file.read(&mut [0]).await.map_err(failure)? != 0 {
                return Err(mismatch());
            }
            return self.put_if_absent(path, &bytes).await;
        }
        let upload = self.client.create_multipart(&k).await.map_err(failure)?;
        let result = async {
            let mut remaining = size;
            let mut parts = Vec::new();
            while remaining > 0 {
                let n = part.min(remaining);
                let mut bytes = vec![0; usize::try_from(n).map_err(|_| mismatch())?];
                file.read_exact(&mut bytes).await.map_err(|_| mismatch())?;
                let id = self
                    .client
                    .put_part(&k, &upload, parts.len(), bytes.into())
                    .await
                    .map_err(failure)?;
                parts.push(id);
                remaining -= n;
            }
            if file.read(&mut [0]).await.map_err(failure)? != 0 {
                return Err(mismatch());
            }
            created(self.completion.complete_multipart(&k, &upload, parts).await)
        }
        .await;
        if !matches!(result, Ok(true)) {
            self.client
                .abort_multipart(&k, &upload)
                .await
                .map_err(failure)?
        }
        result
    }
    async fn download_to(
        &self,
        path: &str,
        destination: &Path,
        max_bytes: u64,
    ) -> ServiceResult<u64> {
        let result = self
            .client
            .get(&key(path)?)
            .await
            .map_err(|e| read_error(e, path))?;
        if result.meta.size > max_bytes {
            return Err(over_budget());
        }
        let mut stream = result.into_stream();
        let mut target = tokio::fs::File::create(destination)
            .await
            .map_err(failure)?;
        let mut total = 0u64;
        while let Some(chunk) = stream.try_next().await.map_err(failure)? {
            total = total
                .checked_add(chunk.len() as u64)
                .filter(|n| *n <= max_bytes)
                .ok_or_else(over_budget)?;
            target.write_all(&chunk).await.map_err(failure)?;
        }
        target.flush().await.map_err(failure)?;
        Ok(total)
    }
}
