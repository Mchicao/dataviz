use dataviz_service_catalog::workspaces::workspace_lock_key;
use dataviz_service_core::read_secret;
use dataviz_service_http::{issuer_scoped_principal_id, parse_issuer_keys};
use dataviz_service_store::PostgresStore;
use serde_json::Value;

const STORE_ERROR: &str =
    "Tenant provisioning failed. Check the migrated database and operator login.";
const INVALID_KEYS: &str = "DATAVIZ_JWKS_JSON must map trusted issuers to key sets.";

#[derive(Debug, PartialEq)]
pub struct Request {
    id: String,
    name: String,
    subject: String,
    issuer: Option<String>,
    dry_run: bool,
}

fn valid_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && !value.starts_with("--")
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

pub fn parse(args: &[&str]) -> Result<Request, &'static str> {
    let [
        "--tenant-id",
        id,
        "--name",
        name,
        "--owner-subject",
        subject,
        flags @ ..,
    ] = args
    else {
        return Err(super::USAGE);
    };
    let flags = flags.strip_suffix(&["--dry-run"]).unwrap_or(flags);
    let issuer = match flags {
        [] => None,
        ["--owner-issuer", issuer]
            if !issuer.is_empty()
                && issuer.trim() == *issuer
                && !issuer.contains(char::is_control)
                && !issuer.starts_with("--") =>
        {
            Some(issuer.to_string())
        }
        _ => return Err(super::USAGE),
    };
    if !valid_id(id) {
        return Err("Invalid tenant ID. Use 1-128 ASCII letters, digits, underscores or hyphens.");
    }
    if !valid_id(subject) {
        return Err("Invalid owner subject. Supply the Logto user ID, not an email or scoped ID.");
    }
    if name.trim() != *name
        || !(1..=100).contains(&name.chars().count())
        || name.contains(char::is_control)
    {
        return Err(
            "Use a tenant name of 1-100 characters without controls or surrounding whitespace.",
        );
    }
    Ok(Request {
        id: id.to_string(),
        name: name.to_string(),
        subject: subject.to_string(),
        issuer,
        dry_run: args.last() == Some(&"--dry-run"),
    })
}

fn principal_id(request: &Request, keys: &Value) -> Result<String, &'static str> {
    let sets = keys
        .as_object()
        .filter(|sets| !sets.is_empty())
        .ok_or(INVALID_KEYS)?;
    let issuer = match request.issuer.as_deref() {
        Some(issuer) if sets.contains_key(issuer) => issuer,
        Some(_) => return Err("Unknown owner issuer in DATAVIZ_JWKS_JSON."),
        None if sets.len() == 1 => sets.keys().next().ok_or(INVALID_KEYS)?,
        None => return Err("Multiple issuers configured. Supply --owner-issuer."),
    };
    for (name, set) in sets {
        if name.is_empty()
            || name.trim() != name
            || name.contains(char::is_control)
            || set["keys"].as_array().is_none_or(Vec::is_empty)
        {
            return Err(INVALID_KEYS);
        }
        if sets.len() > 1 || set.get("tenant_ids").is_some() {
            let ids = set["tenant_ids"]
                .as_array()
                .filter(|ids| !ids.is_empty())
                .ok_or(INVALID_KEYS)?;
            if ids.iter().any(|id| id.as_str() == Some(&request.id)) != (name == issuer) {
                return Err("The selected issuer must exclusively serve this tenant.");
            }
        }
    }
    Ok(if sets.len() > 1 {
        issuer_scoped_principal_id(issuer, &request.subject)
    } else {
        request.subject.clone()
    })
}

fn existing(
    request: &Request,
    name: &str,
    status: &str,
    assigned: bool,
) -> Result<&'static str, &'static str> {
    if status != "active" {
        return Err("Tenant is inactive. Provisioning cannot reactivate it.");
    }
    if name != request.name {
        return Err("Tenant ID already exists with a different name.");
    }
    if !assigned {
        return Err(
            "Tenant already exists without this owner. An existing manager must grant access.",
        );
    }
    Ok("already exists")
}

async fn apply(
    store: &PostgresStore,
    request: &Request,
    owner: &str,
) -> Result<&'static str, &'static str> {
    let id = &request.id;
    let tx = store.transaction(id).await.map_err(|_| STORE_ERROR)?;
    let active: bool = tx.query_one(
        "SELECT row_security_active('public.tenants'::regclass) AND row_security_active('public.role_assignments'::regclass)",
        &[],
    ).await.map_err(|_| STORE_ERROR)?.try_get(0).map_err(|_| STORE_ERROR)?;
    if !active {
        return Err("Tenant and role row security must be active for the operator login.");
    }
    tx.execute(
        "SELECT pg_advisory_xact_lock($1::bigint)",
        &[&workspace_lock_key(id)],
    )
    .await
    .map_err(|_| STORE_ERROR)?;
    let row = tx
        .query_opt(
            "SELECT name, status, EXISTS (
             SELECT 1 FROM public.role_assignments WHERE tenant_id = $1 AND resource_id = $1
             AND scope = 'organization' AND role = 'owner' AND principal_id = $2
         ) FROM public.tenants WHERE id = $1 FOR UPDATE",
            &[id, &owner],
        )
        .await
        .map_err(|_| STORE_ERROR)?;
    if let Some(row) = row {
        let result = existing(
            request,
            row.try_get(0).map_err(|_| STORE_ERROR)?,
            row.try_get(1).map_err(|_| STORE_ERROR)?,
            row.try_get(2).map_err(|_| STORE_ERROR)?,
        );
        tx.rollback().await.map_err(|_| STORE_ERROR)?;
        return result;
    }
    if request.dry_run {
        tx.rollback().await.map_err(|_| STORE_ERROR)?;
        return Ok("would create tenant and first owner");
    }
    tx.execute(
        "INSERT INTO public.tenants(id, name) VALUES ($1, $2)",
        &[id, &request.name],
    )
    .await
    .map_err(|_| STORE_ERROR)?;
    tx.execute(
        "INSERT INTO public.role_assignments(tenant_id, principal_id, scope, resource_id, role)
         VALUES ($1, $2, 'organization', $1, 'owner')",
        &[id, &owner],
    )
    .await
    .map_err(|_| STORE_ERROR)?;
    tx.commit().await.map_err(|_| STORE_ERROR)?;
    Ok("created tenant and first owner")
}

pub async fn run(request: Request) -> Result<String, String> {
    let keys = parse_issuer_keys(read_secret("DATAVIZ_JWKS_JSON")?.as_bytes())
        .map_err(|_| "Invalid DATAVIZ_JWKS_JSON")?;
    let owner = principal_id(&request, &keys)?;
    let store = PostgresStore::new(
        &read_secret("DATAVIZ_ADMIN_DATABASE_URL")?,
        Default::default(),
    )
    .await
    .map_err(|_| STORE_ERROR)?;
    let result = apply(&store, &request, &owner).await;
    store.close().await;
    Ok(format!(
        "Tenant {} {}\nIf DATAVIZ_WORKER_TENANTS lists tenant ids instead of *, add {} and recreate the API, worker and monitor together before importing.",
        request.id, result?, request.id
    ))
}

#[cfg(test)]
mod tests;
