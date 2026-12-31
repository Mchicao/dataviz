use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{body::Body, extract::Request, http::Method, response::Response};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use dataviz_service_core::{
    Permission, Principal, Scope, ServiceError, ServiceResult, UploadLink, UploadLinkState,
    time::zuluformat,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    AppState, Endpoint, LinkClaim, MAX_UPLOAD_BYTES,
    http::*,
    router::Context,
    uploads::{MAX_UPLOAD_TIME, Stored, format},
};

const TOKEN_HEADER: &str = "x-upload-link";
const MAX_TOKEN_CHARS: usize = 1_024;
const CLAIM_SECONDS: i32 = 60;
const STORAGE_SECONDS: i32 = 600;
const RENEW_AFTER: Duration = Duration::from_secs(20);
const INVALID: &str = "INVALID_UPLOAD_LINK_REQUEST";

fn refused() -> ServiceError {
    error(403, "UPLOAD_LINK_INVALID")
}

fn busy() -> ServiceError {
    error(409, "UPLOAD_LINK_BUSY")
}

fn new_token(tenant: &str) -> String {
    let random = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()].map(Uuid::into_bytes);
    format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(tenant),
        URL_SAFE_NO_PAD.encode(Sha256::digest(random.concat()))
    )
}

fn token_digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn claimed_tenant(token: &str) -> Option<String> {
    if token.len() > MAX_TOKEN_CHARS {
        return None;
    }
    let (tenant, _) = token.split_once('.')?;
    let tenant = String::from_utf8(URL_SAFE_NO_PAD.decode(tenant).ok()?).ok()?;
    (!tenant.is_empty() && !tenant.chars().any(char::is_control)).then_some(tenant)
}

pub(crate) struct Claim {
    app: Arc<AppState>,
    tenant_id: String,
    link_id: String,
    id: String,
    renewed: Instant,
    held: bool,
}

impl Claim {
    async fn take(app: Arc<AppState>, link: &UploadLink) -> ServiceResult<Self> {
        let mut claim = Self {
            app,
            tenant_id: link.tenant_id.clone(),
            link_id: link.id.clone(),
            id: Uuid::new_v4().to_string(),
            renewed: Instant::now(),
            held: false,
        };
        claim.held = claim
            .app
            .store
            .claim_upload_link(claim.key(), CLAIM_SECONDS)
            .await?;
        if claim.held { Ok(claim) } else { Err(busy()) }
    }

    fn key(&self) -> LinkClaim<'_> {
        LinkClaim {
            tenant_id: &self.tenant_id,
            link_id: &self.link_id,
            claim_id: &self.id,
        }
    }

    pub async fn renew(&mut self) -> ServiceResult<()> {
        if self.renewed.elapsed() < RENEW_AFTER {
            return Ok(());
        }
        self.renewed = Instant::now();
        let held = self
            .app
            .store
            .hold_upload_link(self.key(), CLAIM_SECONDS)
            .await;
        if matches!(held, Ok(false)) {
            Err(busy())
        } else {
            Ok(())
        }
    }

    pub async fn hold_for_storage(&self) -> ServiceResult<()> {
        let held = self
            .app
            .store
            .hold_upload_link(self.key(), STORAGE_SECONDS)
            .await?;
        if held { Ok(()) } else { Err(busy()) }
    }

    async fn complete(&mut self, stored: &Stored) -> ServiceResult<()> {
        let size = i64::try_from(stored.size).map_err(ServiceError::internal)?;
        let completed = self
            .app
            .store
            .complete_upload_link(self.key(), &stored.key, size)
            .await?;
        self.held = false;
        if completed { Ok(()) } else { Err(busy()) }
    }

    async fn release(mut self) {
        if std::mem::take(&mut self.held)
            && let Err(cause) = self.app.store.release_upload_link(self.key()).await
        {
            tracing::warn!(%cause, "upload link release failed");
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if !std::mem::take(&mut self.held) {
            return;
        }
        let (app, tenant_id, link_id, id) = (
            self.app.clone(),
            std::mem::take(&mut self.tenant_id),
            std::mem::take(&mut self.link_id),
            std::mem::take(&mut self.id),
        );
        tokio::spawn(async move {
            let claim = LinkClaim {
                tenant_id: &tenant_id,
                link_id: &link_id,
                claim_id: &id,
            };
            if let Err(cause) = app.store.release_upload_link(claim).await {
                tracing::warn!(%cause, "upload link release failed");
            }
        });
    }
}

impl Context {
    pub(crate) async fn create_link(&self, body: Body) -> ServiceResult<Response> {
        if !self.worker_admission_required() {
            self.scope(&[Scope::Write, Scope::Run])?;
            self.authorize(Permission::Write).await?;
        }
        self.query_keys(&[], INVALID)?;
        let input = self.json(body, INVALID).await?;
        let name = input["source_name"]
            .as_str()
            .filter(|_| fields(&input, &["source_name"]))
            .ok_or_else(|| invalid(INVALID))?;
        let format = format(name)?;
        self.uploads()?;
        let token = new_token(&self.p.tenant_id);
        let link = self
            .write_effect(self.app.store.create_upload_link(
                &self.p,
                self.project(),
                name,
                &token_digest(&token),
            ))
            .await?;
        let origin = self.app.origins[0].trim_end_matches('/');
        reply(
            201,
            json!({
                "link_id": link.id,
                "source_name": link.source_name,
                "source_kind": format.kind,
                "upload_url": format!("{origin}/api/upload-links/file"),
                "browser_url": format!("{origin}/upload#{token}"),
                "token": token,
                "expires_at": zuluformat(link.expires_at),
                "max_bytes": MAX_UPLOAD_BYTES,
            }),
        )
        .await
    }

    pub(crate) async fn link_status(&self) -> ServiceResult<Response> {
        self.scope(&[Scope::Write, Scope::Run])?;
        self.authorize(Permission::Write).await?;
        self.query_keys(&[], INVALID)?;
        let missing = || error(404, "UPLOAD_LINK_NOT_FOUND");
        let id = self.id("link_id");
        Uuid::parse_str(id).map_err(|_| missing())?;
        let link = self
            .app
            .store
            .upload_link(&self.p, self.project(), id)
            .await?
            .ok_or_else(missing)?;
        let mut out = json!({
            "link_id": link.id,
            "status": link.state.as_str(),
            "source_name": link.source_name,
            "source_kind": format(&link.source_name)?.kind,
            "expires_at": zuluformat(link.expires_at),
        });
        if link.state == UploadLinkState::Completed {
            out["source_key"] = json!(link.source_key);
            out["size_bytes"] = json!(link.size_bytes);
        }
        ok(out).await
    }
}

pub(crate) async fn file(app: Arc<AppState>, req: Request) -> ServiceResult<Response> {
    if app.uploads.is_none() {
        return Err(unavailable("UPLOADS_UNAVAILABLE"));
    }
    let (parts, body) = req.into_parts();
    let token = header_value(&parts.headers, TOKEN_HEADER);
    let tenant = claimed_tenant(token).ok_or_else(refused)?;
    let link = app
        .store
        .usable_upload_link(&tenant, &token_digest(token))
        .await?
        .ok_or_else(refused)?;
    let context = Context {
        p: Principal {
            id: link.principal_id.clone(),
            tenant_id: link.tenant_id.clone(),
            issuer: link.issuer.clone(),
            audiences: BTreeSet::new(),
            scopes: BTreeSet::new(),
            roles: BTreeSet::new(),
            email: None,
            expires_at: Utc::now() + MAX_UPLOAD_TIME * 2,
        },
        app,
        endpoint: Endpoint::UploadLinkFile,
        method: parts.method,
        headers: parts.headers,
        path: HashMap::from([("project_id".to_owned(), link.project_id.clone())]),
        params: HashMap::new(),
    };
    if context.worker_admission_required() {
        context.admit_worker_request(true).await?;
    } else {
        context.consume(1).await?;
        context.authorize(Permission::Write).await?;
    }
    let format = format(&link.source_name)?;
    if context.method != Method::POST {
        return ok(page(&link)).await;
    }
    let _slot = context.upload_slot()?;
    let mut claim = Claim::take(context.app.clone(), &link).await?;
    let stored = match context.store_upload(format, body, Some(&mut claim)).await {
        Ok(stored) => claim.complete(&stored).await.map(|()| stored),
        Err(refusal) => Err(refusal),
    };
    match stored {
        Ok(stored) => stored.reply(&link.source_name, format).await,
        Err(refusal) => {
            claim.release().await;
            Err(refusal)
        }
    }
}

fn page(link: &UploadLink) -> Value {
    json!({
        "source_name": link.source_name,
        "expires_at": zuluformat(link.expires_at),
        "max_bytes": MAX_UPLOAD_BYTES,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_name_their_tenant_and_never_repeat() {
        let (first, second) = (new_token("tenant-ñ"), new_token("tenant-ñ"));
        assert_ne!(first, second);
        assert_eq!(first.split_once('.').unwrap().1.len(), 43);
        assert_eq!(claimed_tenant(&first).as_deref(), Some("tenant-ñ"));
        assert_eq!(token_digest(&first).len(), 64);
    }

    #[test]
    fn malformed_tokens_name_no_tenant() {
        let control = format!("{}.x", URL_SAFE_NO_PAD.encode("a\0b"));
        let long = format!("{}.x", "YWJj".repeat(MAX_TOKEN_CHARS));
        for token in ["", "abc", ".abc", "***.abc", "_w.abc", &control, &long] {
            assert_eq!(claimed_tenant(token), None);
        }
    }
}
