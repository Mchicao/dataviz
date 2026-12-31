use dataviz_service_core::{
    read_secret,
    write_receipt::{UnresolvedWrite, VerifiedWriteOutcome, WriteReceipt},
};
use dataviz_service_store::PostgresStore;

pub const USAGE: &str = "dataviz-server reconcile-write --tenant ID --principal ID --operation METHOD:ENDPOINT --digest SHA256 --attempt NUMBER --observed pending|uncertain --verified applied|no-effect-after-quiescence\nUse DATAVIZ_ADMIN_DATABASE_URL. Stop the writer and verify the external outcome before enabling a retry. Use only the digest from write_reconciliation_required.";

#[derive(Debug, PartialEq)]
pub struct Request {
    tenant: String,
    principal: String,
    operation: String,
    digest: String,
    attempt: i64,
    observed: UnresolvedWrite,
    verified: VerifiedWriteOutcome,
}

pub fn parse(args: &[&str]) -> Result<Request, &'static str> {
    let [
        "--tenant",
        tenant,
        "--principal",
        principal,
        "--operation",
        operation,
        "--digest",
        digest,
        "--attempt",
        attempt,
        "--observed",
        observed,
        "--verified",
        verified,
    ] = args
    else {
        return Err(USAGE);
    };
    if [tenant, principal, operation]
        .iter()
        .any(|s| s.trim().is_empty() || s.contains(char::is_control))
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err(USAGE);
    }
    Ok(Request {
        tenant: tenant.to_string(),
        principal: principal.to_string(),
        operation: operation.to_string(),
        digest: digest.to_string(),
        attempt: attempt
            .parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or(USAGE)?,
        observed: match *observed {
            "pending" => UnresolvedWrite::Pending,
            "uncertain" => UnresolvedWrite::Uncertain,
            _ => return Err(USAGE),
        },
        verified: match *verified {
            "applied" => VerifiedWriteOutcome::Applied,
            "no-effect-after-quiescence" => VerifiedWriteOutcome::NoEffectAfterQuiescence,
            _ => return Err(USAGE),
        },
    })
}

pub async fn run(request: Request) -> Result<(), String> {
    let url = read_secret("DATAVIZ_ADMIN_DATABASE_URL")?;
    let store = PostgresStore::new(&url, Default::default())
        .await
        .map_err(|_| "Cannot initialize the reconciliation store")?;
    let receipt = WriteReceipt {
        tenant: request.tenant,
        principal: request.principal,
        operation: request.operation,
        key_digest: request.digest,
    };
    let result = store
        .reconcile_write(
            &receipt,
            request.attempt,
            request.observed,
            request.verified,
        )
        .await;
    store.close().await;
    result.map_err(|error|format!("Could not confirm reconciliation ({}). Check the current attempt and state before retrying.",error.code))?;
    println!(
        "Reconciled attempt {} as {:?}",
        request.attempt, request.verified
    );
    Ok(())
}

#[test]
fn reconciliation_requires_a_specific_attempt_and_verified_outcome() {
    let digest = "a".repeat(64);
    let mut args = [
        "--tenant",
        "t",
        "--principal",
        "p",
        "--operation",
        "POST:Analysis",
        "--digest",
        &digest,
        "--attempt",
        "2",
        "--observed",
        "pending",
        "--verified",
        "applied",
    ];
    assert_eq!(parse(&args).unwrap().attempt, 2);
    for (index, bad) in [
        (7, "plain-key"),
        (9, "0"),
        (11, "completed"),
        (13, "retryable"),
    ] {
        let original = args[index];
        args[index] = bad;
        assert!(parse(&args).is_err());
        args[index] = original;
    }
}
