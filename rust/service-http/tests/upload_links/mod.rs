use bytes::Bytes;
use sha2::{Digest, Sha256};

use super::*;

const LINKS: &str = "/api/projects/p1/upload-links";
const FILE: &str = "/api/upload-links/file";
const WORKBOOK: &str = "<?xml version='1.0'?><workbook/>";

#[derive(Debug)]
pub struct Row {
    pub link: UploadLink,
    pub token_sha256: String,
    pub claim: Option<String>,
}

impl Row {
    pub fn usable(&self) -> bool {
        self.link.state != UploadLinkState::Completed && self.link.expires_at > Utc::now()
    }
}

impl Fake {
    pub fn new_link(
        &self,
        p: &Principal,
        project: &str,
        name: &str,
        token_sha256: &str,
    ) -> ServiceResult<UploadLink> {
        let mut rows = self.links.lock().unwrap();
        if rows.iter().filter(|row| row.usable()).count() >= 10 {
            return Err(ServiceError::new("", 429, "UPLOAD_LINKS_LIMIT"));
        }
        let link = UploadLink {
            id: uuid::Uuid::new_v4().to_string(),
            tenant_id: p.tenant_id.clone(),
            project_id: project.into(),
            principal_id: p.id.clone(),
            issuer: p.issuer.clone(),
            source_name: name.into(),
            expires_at: Utc::now() + Duration::minutes(15),
            state: UploadLinkState::Open,
            source_key: None,
            size_bytes: None,
        };
        rows.push(Row {
            link: link.clone(),
            token_sha256: token_sha256.into(),
            claim: None,
        });
        Ok(link)
    }

    pub fn find_link(&self, wanted: impl Fn(&Row) -> bool) -> Option<UploadLink> {
        let rows = self.links.lock().unwrap();
        rows.iter().find(|row| wanted(row)).map(|row| {
            let mut link = row.link.clone();
            if row.claim.is_some() {
                link.state = UploadLinkState::Uploading;
            } else if link.state == UploadLinkState::Open && !row.usable() {
                link.state = UploadLinkState::Expired;
            }
            link
        })
    }

    pub fn change_link(&self, claim: LinkClaim<'_>, change: impl FnOnce(&mut Row) -> bool) -> bool {
        self.links
            .lock()
            .unwrap()
            .iter_mut()
            .find(|row| {
                (row.link.tenant_id.as_str(), row.link.id.as_str())
                    == (claim.tenant_id, claim.link_id)
            })
            .is_some_and(change)
    }
}

struct Site {
    app: Router,
    fake: Arc<Fake>,
    objects: Arc<MemoryObjects>,
    staging: tempfile::TempDir,
}

fn site() -> Site {
    let (mut state, fake) = setup();
    let objects = Arc::new(MemoryObjects::default());
    let staging = tempfile::tempdir().unwrap();
    state.uploads = Some(Uploads {
        objects: objects.clone(),
        staging: staging.path().join("uploads"),
    });
    Site {
        app: build_router(state),
        fake,
        objects,
        staging,
    }
}

impl Site {
    async fn link(&self, name: &str) -> Value {
        let made = post(&self.app, LINKS, "admin", json!({"source_name": name})).await;
        assert_eq!(made.status, 201);
        made.json()
    }

    async fn send(&self, token: &str, body: impl Into<Body>) -> Reply {
        send(
            &self.app,
            "POST",
            FILE,
            "",
            body,
            &[("x-upload-link", token)],
        )
        .await
    }

    async fn status(&self, link: &Value) -> Value {
        let path = format!("{LINKS}/{}", link["link_id"].as_str().unwrap());
        get(&self.app, &path, "admin").await.json()
    }

    async fn stored(&self) -> usize {
        self.objects.list("").await.unwrap().len()
    }
}

fn token(link: &Value) -> &str {
    link["token"].as_str().unwrap()
}

#[tokio::test]
async fn unserved_worker_does_not_claim_an_existing_link() {
    let site = site();
    let link = site.link("Sales.twb").await;
    let mut state = AppState::new(
        site.fake.clone(),
        site.fake.clone(),
        vec![ORIGIN.into()],
        vec!["testserver".into()],
    )
    .unwrap();
    state.worker_tenants = Some(vec!["other".into()]);
    state.uploads = Some(Uploads {
        objects: site.objects.clone(),
        staging: site.staging.path().join("uploads"),
    });
    let app = build_router(state);
    let headers = [("x-upload-link", token(&link))];
    assert_eq!(send(&app, "GET", FILE, "", "", &headers).await.status, 200);
    site.fake.quota.lock().unwrap().clear();
    send(&app, "POST", FILE, "", WORKBOOK, &headers)
        .await
        .error(503, "WORKER_TENANT_UNSERVED");
    assert!(site.fake.quota.lock().unwrap().is_empty());
    assert!(site.fake.links.lock().unwrap()[0].claim.is_none());
    assert_eq!(site.stored().await, 0);
    assert_eq!(site.send(token(&link), WORKBOOK).await.status, 201);
}

#[tokio::test]
async fn write_receipts_reject_missing_keys_and_allow_a_corrected_first_attempt() {
    let site = site();
    let body = json!({"source_name":"Sales.twb"}).to_string();
    let content = ("content-type", "application/json");
    raw_send(&site.app, "POST", LINKS, "admin", body.clone(), &[content])
        .await
        .error(428, "IDEMPOTENCY_KEY_REQUIRED");
    let key = ("idempotency-key", "corrected");
    raw_send(
        &site.app,
        "POST",
        LINKS,
        "admin",
        body.clone(),
        &[content, key, key],
    )
    .await
    .error(400, "INVALID_IDEMPOTENCY_KEY");
    raw_send(&site.app, "POST", LINKS, "admin", "{}", &[content, key])
        .await
        .error(400, "INVALID_UPLOAD_LINK_REQUEST");
    assert!(site.fake.receipts.lock().unwrap().is_empty());
    assert_eq!(
        raw_send(&site.app, "POST", LINKS, "admin", body, &[content, key])
            .await
            .status,
        201
    );
    assert_eq!(site.fake.links.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn write_receipts_block_a_second_upload_after_lost_settlement() {
    let site = site();
    let upload = || {
        raw_send(
            &site.app,
            "POST",
            "/api/projects/p1/uploads?name=Sales.twb",
            "admin",
            WORKBOOK,
            &[("idempotency-key", "lost")],
        )
    };
    site.fake.fail_settlement.store(true, SeqCst);
    upload().await.error(409, "WRITE_RECONCILIATION_REQUIRED");
    site.fake.fail_settlement.store(false, SeqCst);
    upload().await.error(409, "WRITE_RECONCILIATION_REQUIRED");
    assert_eq!(site.stored().await, 1);
}

#[tokio::test]
async fn repeated_link_issue_never_returns_a_second_secret() {
    let site = site();
    let create = || {
        send(
            &site.app,
            "POST",
            LINKS,
            "admin",
            json!({"source_name":"Sales.twb"}).to_string(),
            &[
                ("idempotency-key", "one-link"),
                ("content-type", "application/json"),
            ],
        )
    };
    let (a, b) = tokio::join!(create(), create());
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(statuses, [201, 409]);
    create().await.error(409, "DUPLICATE_WRITE");
    assert_eq!(site.fake.links.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_link_uploads_one_file_without_a_session() {
    let site = site();
    let link = site.link("Sales.twb").await;
    assert_eq!(link["upload_url"], format!("{ORIGIN}{FILE}"));
    assert_eq!(
        link["browser_url"],
        format!("{ORIGIN}/upload#{}", token(&link))
    );
    assert_eq!(link["max_bytes"], MAX_UPLOAD_BYTES);
    assert_eq!(site.status(&link).await["status"], "open");
    {
        let rows = site.fake.links.lock().unwrap();
        assert_eq!(
            rows[0].token_sha256,
            hex::encode(Sha256::digest(token(&link)))
        );
        assert!(!format!("{rows:?}").contains(token(&link)));
    }
    let page = send(
        &site.app,
        "GET",
        FILE,
        "",
        "",
        &[("x-upload-link", token(&link))],
    )
    .await;
    assert_eq!(page.status, 200);
    assert_eq!(page.json()["source_name"], "Sales.twb");
    let sent = site.send(token(&link), WORKBOOK).await;
    assert_eq!(sent.status, 201);
    let sent = sent.json();
    let key = sent["source_key"].as_str().unwrap();
    assert!(key.starts_with("tenant-alpha/uploads/p1/") && key.ends_with(".twb"));
    assert_eq!(site.objects.get(key).await.unwrap(), WORKBOOK.as_bytes());
    assert_eq!(sent["source_kind"], "tableau");
    let status = site.status(&link).await;
    assert_eq!(status["status"], "completed");
    for field in ["source_key", "source_name", "source_kind", "size_bytes"] {
        assert_eq!(status[field], sent[field], "{field}");
    }
    let left = std::fs::read_dir(site.staging.path().join("uploads")).unwrap();
    assert_eq!(left.count(), 0);
    site.send(token(&link), WORKBOOK)
        .await
        .error(403, "UPLOAD_LINK_INVALID");
    assert_eq!(site.stored().await, 1);
}

#[tokio::test]
async fn links_need_the_same_access_as_an_upload() {
    let site = site();
    let body = json!({"source_name": "Sales.twb"});
    for (path, who, body, status, code) in [
        (LINKS, "", body.clone(), 401, "OIDC_TOKEN_INVALID"),
        (LINKS, "reader", body.clone(), 403, "ACCESS_DENIED"),
        (
            "/api/projects/p2/upload-links",
            "admin",
            body.clone(),
            403,
            "ACCESS_DENIED",
        ),
        (
            LINKS,
            "admin",
            json!({"source_name": "Sales.exe"}),
            415,
            "UPLOAD_TYPE_UNSUPPORTED",
        ),
        (
            LINKS,
            "admin",
            json!({"source_name": "../Sales.twb"}),
            400,
            "UPLOAD_NAME_INVALID",
        ),
        (
            LINKS,
            "admin",
            json!({}),
            400,
            "INVALID_UPLOAD_LINK_REQUEST",
        ),
        (
            LINKS,
            "admin",
            json!({"source_name": "Sales.twb", "minutes": 60}),
            400,
            "INVALID_UPLOAD_LINK_REQUEST",
        ),
    ] {
        post(&site.app, path, who, body).await.error(status, code);
    }
    assert!(site.fake.links.lock().unwrap().is_empty());
    get(&site.app, &format!("{LINKS}/missing"), "admin")
        .await
        .error(404, "UPLOAD_LINK_NOT_FOUND");
    for _ in 0..10 {
        site.link("Sales.twb").await;
    }
    post(&site.app, LINKS, "admin", body)
        .await
        .error(429, "UPLOAD_LINKS_LIMIT");
}

#[tokio::test]
async fn unusable_tokens_all_get_the_same_answer() {
    let site = site();
    let link = site.link("Sales.twb").await;
    let (tenant, secret) = token(&link).split_once('.').unwrap();
    let foreign = format!("b3RoZXI.{secret}");
    let unknown = format!("{tenant}.{}", "A".repeat(43));
    let expected = site.send("", WORKBOOK).await.text;
    for bad in [foreign.as_str(), &unknown, secret, "%%%.x", tenant] {
        let refused = site.send(bad, WORKBOOK).await;
        assert_eq!((refused.status, &refused.text), (403, &expected));
    }
    let charged = site.fake.quota.lock().unwrap().len();
    assert_eq!(charged, 1);
    site.fake.links.lock().unwrap()[0].link.expires_at = Utc::now() - Duration::seconds(1);
    let refused = site.send(token(&link), WORKBOOK).await;
    assert_eq!((refused.status, &refused.text), (403, &expected));
    assert_eq!(site.status(&link).await["status"], "expired");
    assert_eq!(site.stored().await, 0);
}

#[tokio::test]
async fn a_refused_file_can_be_sent_again() {
    let site = site();
    let link = site.link("Sales.twb").await;
    for (body, code) in [
        ("", "UPLOAD_EMPTY"),
        ("PK\x03\x04", "UPLOAD_CONTENT_INVALID"),
    ] {
        site.send(token(&link), body).await.error(400, code);
        assert_eq!(site.status(&link).await["status"], "open");
    }
    let broken = Body::from_stream(stream::iter([
        Ok(Bytes::from_static(b"<work")),
        Err(std::io::Error::other("closed")),
    ]));
    site.send(token(&link), broken)
        .await
        .error(400, "BAD_REQUEST");
    assert_eq!(site.stored().await, 0);
    assert_eq!(site.send(token(&link), WORKBOOK).await.status, 201);
}

#[tokio::test]
async fn one_of_two_simultaneous_uploads_wins() {
    let site = site();
    let link = site.link("Sales.twb").await;
    let (first, second) = tokio::join!(
        site.send(token(&link), slow()),
        site.send(token(&link), slow())
    );
    let mut answers = [first.status, second.status];
    answers.sort_unstable();
    assert_eq!(answers, [201, 409]);
    assert_eq!(site.stored().await, 1);
}

fn slow() -> Body {
    Body::from_stream(stream::once(async {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        Ok::<_, std::io::Error>(Bytes::from_static(WORKBOOK.as_bytes()))
    }))
}

#[tokio::test]
async fn an_abandoned_upload_frees_its_link() {
    let site = site();
    let link = site.link("Sales.twb").await;
    let silent = Body::from_stream(stream::pending::<std::io::Result<Bytes>>());
    let wait = std::time::Duration::from_millis(50);
    assert!(
        tokio::time::timeout(wait, site.send(token(&link), silent))
            .await
            .is_err()
    );
    tokio::time::sleep(wait).await;
    assert_eq!(site.send(token(&link), WORKBOOK).await.status, 201);
}

#[tokio::test]
async fn permission_quota_and_slots_are_checked_at_upload_time() {
    let site = site();
    let link = site.link("Sales.twb").await;
    for later in [1, 2] {
        let reads = site.fake.grant_reads.load(SeqCst);
        site.fake.revoke_at.store(reads + later, SeqCst);
        site.send(token(&link), WORKBOOK)
            .await
            .error(403, "ACCESS_DENIED");
        assert_eq!(site.stored().await, 0);
    }
    site.fake.exhausted.store(true, SeqCst);
    site.send(token(&link), WORKBOOK)
        .await
        .error(429, "QUOTA_EXCEEDED");
    site.fake.exhausted.store(false, SeqCst);
    let others = [site.link("A.twb").await, site.link("B.twb").await];
    let (first, second, third) = tokio::join!(
        site.send(token(&others[0]), slow()),
        site.send(token(&others[1]), slow()),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            site.send(token(&link), WORKBOOK).await
        }
    );
    assert_eq!((first.status, second.status), (201, 201));
    third.error(429, "UPLOADS_BUSY");
    assert_eq!(site.send(token(&link), WORKBOOK).await.status, 201);
}
