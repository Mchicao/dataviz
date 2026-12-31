use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::Utc;
use serde_json::json;

use dataviz_service_catalog::{
    CONNECTOR_BINDING_STALE, CONNECTOR_CREDENTIAL_INVALID, CONNECTOR_CREDENTIALS_KEY_MISSING,
    ConnectorCredentialSecret, ConnectorCredentialService, ConnectorFactory, CredentialCipher,
    CredentialRecord, DEFAULT_KEY_ID, InMemoryDurableBindingRecords, REFRESH_CONNECTOR_UNRESOLVED,
    ResolvedConnector, validate_binding_commit,
};
use dataviz_service_core::ServiceResult;

const PYTHON_VECTOR_KEY_B64: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
const PYTHON_VECTOR_KEY_ID: &str = "k1";
const PYTHON_VECTOR_BLOB_HEX: &str = "75c38e5da11ffa03f9e995ea64caf6761788d449a57bcc7c275ddb46bb6ff7d8d5585dc2d0a04b8025ec9e1e68188f26194b5db71ea51cb2cd2c4bafb5103511be51a10d3b6c80b0bea9d71f5904816dd2ee8b56cabc9fa4d18243e20ee7e35755e88f9a9ffd7e98c74090982c33029040b3cccc6d5c419059e2abfd031fa6433c7791afb096e8a92365b3b71da7390523ebdcd94ab0a946de642ee579f5be6c14d53cdcc819121e3dac63e3eb898d06f30e";
const PYTHON_VECTOR_SECRET_JSON: &str = r#"{"base_url":"https://source.example","allowed_principals":["alice"],"scope":"OPS","ttl_seconds":300,"auth_kind":"token_ref","token":"synthetic-token"}"#;

fn secret_payload(token: &str) -> ConnectorCredentialSecret {
    ConnectorCredentialSecret::validate(&json!({
        "base_url": "https://source.example",
        "allowed_principals": ["alice"],
        "scope": "OPS",
        "ttl_seconds": 300,
        "auth_kind": "token_ref",
        "token": token,
    }))
    .unwrap()
}

fn key_bytes(seed: u8) -> Vec<u8> {
    (0u8..32u8).map(|i| i.wrapping_add(seed)).collect()
}

fn make_cipher(key: Vec<u8>) -> CredentialCipher {
    let mut keys = BTreeMap::new();
    keys.insert(DEFAULT_KEY_ID.to_owned(), key);
    CredentialCipher::new(keys, DEFAULT_KEY_ID).unwrap()
}

struct EchoFactory;

impl ConnectorFactory<(String, String, i64)> for EchoFactory {
    fn build(&self, resolved: ResolvedConnector) -> ServiceResult<(String, String, i64)> {
        Ok((
            resolved.binding.source_id,
            resolved.token,
            resolved.binding_generation,
        ))
    }
}

#[test]
fn decrypts_python_aes_gcm_vector_and_rejects_wrong_aad() {
    let key = CredentialCipher::decode_key(PYTHON_VECTOR_KEY_B64).unwrap();
    let mut keys = BTreeMap::new();
    keys.insert(PYTHON_VECTOR_KEY_ID.to_owned(), key);
    let cipher = CredentialCipher::new(keys, PYTHON_VECTOR_KEY_ID).unwrap();
    let blob = hex::decode(PYTHON_VECTOR_BLOB_HEX).unwrap();

    let plaintext = cipher
        .decrypt("tenant-a", "jira-a", PYTHON_VECTOR_KEY_ID, &blob)
        .unwrap()
        .unwrap();
    assert_eq!(
        std::str::from_utf8(&plaintext).unwrap(),
        PYTHON_VECTOR_SECRET_JSON
    );

    assert!(
        cipher
            .decrypt("tenant-b", "jira-a", PYTHON_VECTOR_KEY_ID, &blob)
            .unwrap()
            .is_err()
    );
    assert!(
        cipher
            .decrypt("tenant-a", "jira-b", PYTHON_VECTOR_KEY_ID, &blob)
            .unwrap()
            .is_err()
    );
    assert!(
        cipher
            .decrypt("tenant-a", "jira-a", "unknown", &blob)
            .unwrap()
            .is_err()
    );
}

#[test]
fn key_rotation_reads_old_keys_and_writes_with_active_key() {
    let old_key = key_bytes(1);
    let new_key = key_bytes(42);

    let mut old_map = BTreeMap::new();
    old_map.insert("v1".to_owned(), old_key.clone());
    let old_cipher = CredentialCipher::new(old_map, "v1").unwrap();
    let (old_id, old_blob) = old_cipher
        .encrypt("tenant-a", "jira-a", b"secret-v1")
        .unwrap();
    assert_eq!(old_id, "v1");

    let mut rotated_map = BTreeMap::new();
    rotated_map.insert("v1".to_owned(), old_key);
    rotated_map.insert("v2".to_owned(), new_key);
    let rotated = CredentialCipher::new(rotated_map, "v2").unwrap();

    assert_eq!(
        rotated
            .decrypt("tenant-a", "jira-a", &old_id, &old_blob)
            .unwrap()
            .unwrap(),
        b"secret-v1"
    );
    let (new_id, new_blob) = rotated.encrypt("tenant-a", "jira-a", b"secret-v2").unwrap();
    assert_eq!(new_id, "v2");
    assert_eq!(
        rotated
            .decrypt("tenant-a", "jira-a", &new_id, &new_blob)
            .unwrap()
            .unwrap(),
        b"secret-v2"
    );
}

#[test]
fn secret_debug_redacts_token_and_validation_rejects_bad_payloads() {
    let secret = secret_payload("synthetic-token");
    assert!(!format!("{secret:?}").contains("synthetic-token"));
    assert_eq!(secret.hostname(), "source.example");
    assert_eq!(
        std::str::from_utf8(&secret.to_json_bytes().unwrap()).unwrap(),
        PYTHON_VECTOR_SECRET_JSON
    );

    assert!(
        ConnectorCredentialSecret::validate(&json!({
            "base_url": "http://source.example",
            "allowed_principals": ["alice"],
            "scope": "OPS",
            "ttl_seconds": 300,
            "auth_kind": "token_ref",
            "token": "tok",
        }))
        .is_err()
    );
    assert!(
        ConnectorCredentialSecret::validate(&json!({
            "base_url": "https://source.example",
            "allowed_principals": ["alice"],
            "scope": "OPS",
            "ttl_seconds": 300,
            "auth_kind": "token_ref",
            "token": "tok",
            "extra": true,
        }))
        .is_err()
    );
}

#[tokio::test]
async fn roundtrip_tamper_wrong_key_and_missing_cipher_fail_closed() {
    let records = Arc::new(InMemoryDurableBindingRecords::new());
    let cipher = make_cipher(key_bytes(0));
    let service = ConnectorCredentialService::new(Arc::clone(&records) as _, Some(cipher));

    let stored = service
        .save(
            "tenant-a",
            "alice",
            "project-a",
            "jira-a",
            &secret_payload("synthetic-token"),
        )
        .await
        .unwrap();
    assert_eq!(stored.key_id, DEFAULT_KEY_ID);
    assert_eq!(stored.binding_generation, 1);
    assert!(stored.ciphertext.is_none());

    let (source_id, token, generation) = service
        .resolve_with(&EchoFactory, "tenant-a", "project-a", "jira-a")
        .await
        .unwrap();
    assert_eq!(source_id, "jira-a");
    assert_eq!(token, "synthetic-token");
    assert_eq!(generation, 1);

    let other_service = ConnectorCredentialService::new(
        Arc::clone(&records) as _,
        Some(make_cipher(key_bytes(99))),
    );
    let wrong_key = other_service
        .resolve("tenant-a", "project-a", "jira-a")
        .await
        .unwrap_err();
    assert_eq!(
        (wrong_key.status, wrong_key.code.as_str()),
        (409, CONNECTOR_CREDENTIAL_INVALID)
    );

    records.corrupt_ciphertext("tenant-a", "project-a", "jira-a");
    let tampered = service
        .resolve("tenant-a", "project-a", "jira-a")
        .await
        .unwrap_err();
    assert_eq!(
        (tampered.status, tampered.code.as_str()),
        (409, CONNECTOR_CREDENTIAL_INVALID)
    );

    records.set_key_id("tenant-a", "project-a", "jira-a", "rotated-away");
    let unknown = service
        .resolve("tenant-a", "project-a", "jira-a")
        .await
        .unwrap_err();
    assert_eq!(
        (unknown.status, unknown.code.as_str()),
        (409, CONNECTOR_CREDENTIAL_INVALID)
    );

    let missing_cipher_store = Arc::new(InMemoryDurableBindingRecords::new());
    let missing_cipher =
        ConnectorCredentialService::new(Arc::clone(&missing_cipher_store) as _, None);
    let save_err = missing_cipher
        .save(
            "tenant-a",
            "alice",
            "project-a",
            "jira-a",
            &secret_payload("t"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        (save_err.status, save_err.code.as_str()),
        (503, CONNECTOR_CREDENTIALS_KEY_MISSING)
    );
    missing_cipher_store.insert_raw(CredentialRecord {
        tenant_id: "tenant-a".to_owned(),
        project_id: "project-a".to_owned(),
        source_id: "jira-a".to_owned(),
        key_id: DEFAULT_KEY_ID.to_owned(),
        created_by: "alice".to_owned(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        binding_generation: 1,
        ciphertext: Some(vec![0u8; 40]),
    });
    let resolve_err = missing_cipher
        .resolve("tenant-a", "project-a", "jira-a")
        .await
        .unwrap_err();
    assert_eq!(
        (resolve_err.status, resolve_err.code.as_str()),
        (409, REFRESH_CONNECTOR_UNRESOLVED)
    );
}

#[tokio::test]
async fn multi_secret_connectors_are_refused_before_anything_is_stored() {
    let service = ConnectorCredentialService::new(
        Arc::new(InMemoryDurableBindingRecords::new()) as _,
        Some(make_cipher(key_bytes(0))),
    );
    let secret = secret_payload("synthetic-token");
    for source in ["trello", "datadog"] {
        let refused = service
            .save("tenant-a", "alice", "project-a", source, &secret)
            .await
            .unwrap_err();
        assert_eq!(
            (refused.status, refused.code.as_str()),
            (400, "CONNECTOR_MULTI_SECRET_UNSUPPORTED")
        );
        assert_eq!(
            refused.message,
            format!(
                "The {source} connector needs more than one secret, and multi-secret connector authentication is not supported yet."
            )
        );
        assert!(
            service
                .get("tenant-a", "project-a", source)
                .await
                .unwrap()
                .is_none()
        );
    }
    for source in ["jira", "hubspot"] {
        service
            .save("tenant-a", "alice", "project-a", source, &secret)
            .await
            .unwrap();
        let resolved = service
            .resolve("tenant-a", "project-a", source)
            .await
            .unwrap();
        assert_eq!(resolved.token, "synthetic-token");
    }
}

#[tokio::test]
async fn durable_bindings_advance_monotonically_and_reject_stale_or_widened_commits() {
    let store = Arc::new(InMemoryDurableBindingRecords::new());
    let service = ConnectorCredentialService::new(store as _, Some(make_cipher(key_bytes(7))));

    let saved = service
        .save(
            "tenant-a",
            "alice",
            "project-a",
            "jira-a",
            &secret_payload("tok-1"),
        )
        .await
        .unwrap();
    assert_eq!(saved.binding_generation, 1);
    assert_eq!(
        service
            .binding_generation("tenant-a", "project-a", "jira-a")
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        service
            .validate_commit(
                "tenant-a",
                "project-a",
                "jira-a",
                1,
                &[vec!["alice".to_owned()]],
            )
            .await
            .unwrap(),
        1
    );

    let widened = service
        .validate_commit(
            "tenant-a",
            "project-a",
            "jira-a",
            1,
            &[vec!["alice".to_owned(), "bob".to_owned()]],
        )
        .await
        .unwrap_err();
    assert_eq!(
        (widened.status, widened.code.as_str()),
        (409, CONNECTOR_BINDING_STALE)
    );

    assert_eq!(
        service
            .disallowed_sources_for_reader("tenant-a", "project-a", "bob")
            .await
            .unwrap(),
        vec!["jira-a"]
    );
    assert!(
        service
            .disallowed_sources_for_reader("tenant-a", "project-a", "alice")
            .await
            .unwrap()
            .is_empty()
    );

    let invalidated = service
        .invalidate_binding("tenant-a", "project-a", "jira-a")
        .await
        .unwrap();
    assert_eq!(invalidated, 2);
    assert_eq!(
        service
            .save_if_generation(
                "tenant-a",
                "alice",
                "project-a",
                "jira-a",
                &secret_payload("tok-1"),
                Some(0)
            )
            .await
            .unwrap_err()
            .code,
        CONNECTOR_BINDING_STALE
    );
    assert_eq!(
        service
            .delete_if_generation("tenant-a", "project-a", "jira-a", Some(1))
            .await
            .unwrap_err()
            .code,
        CONNECTOR_BINDING_STALE
    );
    let stale = validate_binding_commit(1, invalidated, false, None, &[]).unwrap_err();
    assert_eq!(
        (stale.status, stale.code.as_str()),
        (409, CONNECTOR_BINDING_STALE)
    );
    assert_eq!(
        service
            .resolve("tenant-a", "project-a", "jira-a")
            .await
            .unwrap_err()
            .code,
        REFRESH_CONNECTOR_UNRESOLVED
    );
    assert!(
        service
            .delete("tenant-a", "project-a", "jira-a")
            .await
            .unwrap()
    );
    assert_eq!(
        service
            .binding_generation("tenant-a", "project-a", "jira-a")
            .await
            .unwrap(),
        3
    );
}
