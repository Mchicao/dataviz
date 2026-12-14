use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{Failure, Outcome, req_str, require_keys};

const HMAC_BLOCK_SIZE: usize = 64;

pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut key_block = [0u8; HMAC_BLOCK_SIZE];
    if key.len() > HMAC_BLOCK_SIZE {
        let digest = Sha256::digest(key);
        key_block[..digest.len()].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; HMAC_BLOCK_SIZE];
    let mut opad = [0x5cu8; HMAC_BLOCK_SIZE];
    for idx in 0..HMAC_BLOCK_SIZE {
        ipad[idx] ^= key_block[idx];
        opad[idx] ^= key_block[idx];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    std::hint::black_box(diff) == 0
}

pub fn sign_access_token(
    key: &[u8],
    tenant_id: &str,
    object_key: &str,
    method: &str,
    expires_at_iso: &str,
) -> String {
    let payload = format!("{tenant_id}\n{object_key}\n{method}\n{expires_at_iso}");
    let payload_b64 = URL_SAFE.encode(payload.as_bytes());
    let tag = hex::encode(hmac_sha256(key, payload_b64.as_bytes()));
    format!("{payload_b64}.{tag}")
}

fn decode_signing_key(obj: &Map<String, Value>) -> Result<Vec<u8>, Failure> {
    let key_hex = req_str(obj, "key_hex")?;
    let key = hex::decode(key_hex).map_err(|_| Failure::Reject("bad_signing_key"))?;
    if key.len() < 16 {
        return Err(Failure::Reject("bad_signing_key"));
    }
    Ok(key)
}

pub fn op_storage_access_sign(obj: &Map<String, Value>) -> Outcome {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "key_hex",
            "tenant_id",
            "object_key",
            "method",
            "expires_at_iso",
        ],
    )?;
    let key = decode_signing_key(obj)?;
    let tenant_id = req_str(obj, "tenant_id")?;
    let object_key = req_str(obj, "object_key")?;
    let method = req_str(obj, "method")?;
    let expires_at_iso = req_str(obj, "expires_at_iso")?;
    Ok(json!(sign_access_token(
        &key,
        tenant_id,
        object_key,
        method,
        expires_at_iso,
    )))
}

pub fn op_storage_access_verify(obj: &Map<String, Value>) -> Outcome {
    require_keys(
        obj,
        &[
            "protocol",
            "op",
            "key_hex",
            "tenant_id",
            "object_key",
            "method",
            "expires_at_iso",
            "token",
        ],
    )?;
    let key = decode_signing_key(obj)?;
    let tenant_id = req_str(obj, "tenant_id")?;
    let object_key = req_str(obj, "object_key")?;
    let method = req_str(obj, "method")?;
    let expires_at_iso = req_str(obj, "expires_at_iso")?;
    let token = req_str(obj, "token")?;
    let expected = sign_access_token(&key, tenant_id, object_key, method, expires_at_iso);
    if !constant_time_eq(expected.as_bytes(), token.as_bytes()) {
        return Err(Failure::Domain(
            "SignedAccessError",
            "Signed access token signature mismatch.".to_owned(),
        ));
    }
    Ok(Value::Null)
}
